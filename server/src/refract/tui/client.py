"""HTTP client for the loopback dashboard API of the Refract daemon."""

from __future__ import annotations

import http.client
import ipaddress
import json
import socket
import threading
import time
from collections.abc import Iterator
from datetime import datetime
from typing import Any, Self
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import HTTPHandler, ProxyHandler, Request, build_opener

from refract import daemon_control

API = "/dashboard/api"
DASHBOARD_HEADER = "X-Refract-Dashboard"
TIMEOUT_S = 5.0
EVENTS_TIMEOUT_S = 30.0
EVENTS_POLL_S = 0.1
OUTPUT_PAGES = 10


class DaemonUnavailable(Exception):
    """The daemon is not running or does not answer."""


class ApiError(Exception):
    """An error reply from the dashboard API: {error, code, unchanged, recovery}."""

    def __init__(self, status: int, code: str, message: str, recovery: str = "") -> None:
        super().__init__(message)
        self.status = status
        self.code = code
        self.recovery = recovery

    def describe(self) -> str:
        text = f"{self.code}: {self}"
        return f"{text} Recovery: {self.recovery}" if self.recovery else text


class DaemonClient:
    """Reads the endpoint from daemon.json for each call, to follow a restart on a new port."""

    def endpoint(self) -> tuple[str, int] | None:
        info = daemon_control.read_daemon_file()
        return None if info is None else (info[1], info[2])

    def base_url(self) -> str:
        endpoint = self.endpoint()
        if endpoint is None:
            raise DaemonUnavailable("The Refract daemon is not running.")
        return "http://" + daemon_control.netloc(*endpoint)

    def origin(self) -> str:
        return self.base_url()

    def _open(
        self,
        method: str,
        path: str,
        body: dict[str, Any] | None = None,
        timeout: float = TIMEOUT_S,
        *,
        stop: threading.Event | None = None,
    ) -> Any:
        base = self.base_url()
        headers: dict[str, str] = {}
        data = None
        if method == "POST":
            headers = {
                "Origin": self.origin(),
                DASHBOARD_HEADER: "1",
                "Content-Type": "application/json",
            }
            data = json.dumps(body or {}).encode("utf-8")
        request = Request(base + path, data=data, headers=headers, method=method)
        try:
            if stop is not None:
                return _open_stop_aware(request, timeout, stop=stop, poll_s=EVENTS_POLL_S)
            return daemon_control.open_direct(request, timeout)
        except HTTPError as exc:
            raise _api_error(exc) from exc
        except (URLError, http.client.HTTPException, OSError) as exc:
            raise DaemonUnavailable("Cannot reach the Refract daemon.") from exc

    def _json(self, method: str, path: str, body: dict[str, Any] | None = None) -> Any:
        try:
            with self._open(method, path, body) as response:
                raw = response.read()
        except (http.client.HTTPException, URLError, OSError) as exc:
            raise DaemonUnavailable("Cannot reach the Refract daemon.") from exc
        try:
            return json.loads(raw)
        except ValueError as exc:
            raise ApiError(
                200, "invalid_response", "The daemon sent a reply that is not JSON."
            ) from exc

    def jobs(self, **filters: str | int | None) -> dict[str, Any]:
        query = urlencode(
            {key: value for key, value in filters.items() if value not in (None, "")}
        )
        return self._json("GET", f"{API}/jobs" + (f"?{query}" if query else ""))

    def job(self, job_id: str) -> dict[str, Any]:
        return self._json("GET", f"{API}/jobs/{_segment(job_id)}")

    def output(self, job_id: str, after: int = 0) -> dict[str, Any]:
        return self._json("GET", f"{API}/jobs/{_segment(job_id)}/output?after={after}")

    def output_since(self, job_id: str, after: int) -> tuple[list[dict[str, Any]], int, bool]:
        """Read output pages until no more are ready. Returns events, next cursor, and terminal."""
        events: list[dict[str, Any]] = []
        terminal = False
        for _ in range(OUTPUT_PAGES):
            page = self.output(job_id, after)
            events += page.get("events") or []
            after = int(page.get("next") or after)
            terminal = bool(page.get("terminal"))
            if not page.get("has_more"):
                break
        return events, after, terminal

    def targets(self) -> dict[str, Any]:
        return self._json("GET", f"{API}/targets")

    def live(self) -> dict[str, Any]:
        return self._json("GET", f"{API}/live")

    def overview(self) -> dict[str, Any]:
        return self._json("GET", f"{API}/overview")

    def quotas(self) -> dict[str, Any]:
        return self._json("GET", f"{API}/quotas")

    def stats(self, days: int = 7, tz_offset_minutes: int | None = None) -> dict[str, Any]:
        if tz_offset_minutes is None:
            offset = datetime.now().astimezone().utcoffset()
            minutes = int(offset.total_seconds() // 60) if offset is not None else 0
        else:
            minutes = tz_offset_minutes
        return self._json("GET", f"{API}/stats?days={days}&tz_offset_minutes={minutes}")

    def cancel(self, job_id: str) -> dict[str, Any]:
        return self._json("POST", f"{API}/jobs/{_segment(job_id)}/cancel")

    def retry(
        self, from_job: str, target: str | None = None, fresh: bool = False
    ) -> dict[str, Any]:
        body: dict[str, Any] = {"from_job": from_job}
        if target:
            body["target"] = target
        if fresh:
            body["fresh"] = True
        return self._json("POST", f"{API}/jobs", body)

    def answer(self, job_id: str, question_id: str, answer: str) -> dict[str, Any]:
        body = {"question_id": question_id, "answer": answer}
        return self._json("POST", f"{API}/jobs/{_segment(job_id)}/answer", body)

    def events(self, stop: threading.Event) -> Iterator[dict[str, Any]]:
        """Open the SSE stream and yield each data frame until it ends or `stop` is set.

        The HTTP subscription is opened eagerly so callers can reconcile state after subscribing
        without missing events. A read timeout, truncated stream, or drop raises
        DaemonUnavailable.
        """
        if stop.is_set():
            return iter(())
        try:
            response = self._open(
                "GET",
                f"{API}/events",
                timeout=EVENTS_TIMEOUT_S,
                stop=stop,
            )
        except DaemonUnavailable:
            if stop.is_set():
                return iter(())
            raise
        if stop.is_set():
            close_fn = getattr(response, "close", None)
            if callable(close_fn):
                close_fn()
            return iter(())
        return _EventStream(
            response,
            stop,
            idle_timeout_s=EVENTS_TIMEOUT_S,
            poll_s=EVENTS_POLL_S,
        )


class _StopAwareSocket:
    """Wrap a response socket so idle reads poll `stop` without poisoning SocketIO."""

    def __init__(
        self,
        sock: socket.socket,
        stop: threading.Event,
        *,
        idle_timeout_s: float,
        poll_s: float,
    ) -> None:
        self._sock = sock
        self._stop = stop
        self._idle_timeout_s = idle_timeout_s
        self._poll_s = poll_s

    def recv_into(self, buf: Any, nbytes: int = 0, flags: int = 0) -> int:
        deadline = time.monotonic() + self._idle_timeout_s
        while True:
            if self._stop.is_set():
                return 0
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out")
            self._sock.settimeout(min(self._poll_s, remaining))
            try:
                return self._sock.recv_into(buf, nbytes, flags)
            except TimeoutError:
                continue

    def makefile(self, *args: Any, **kwargs: Any) -> Any:
        fileobj = self._sock.makefile(*args, **kwargs)
        raw: Any = getattr(fileobj, "raw", fileobj)
        if raw is not None and isinstance(getattr(raw, "_sock", None), socket.socket):
            raw._sock = self
        return fileobj

    def __getattr__(self, name: str) -> Any:
        return getattr(self._sock, name)


def _loopback_targets(
    host: str,
    port: int,
) -> list[tuple[socket.AddressFamily, tuple[Any, ...]]]:
    cleaned = host.strip().strip("[]")
    if cleaned.lower() == "localhost":
        targets: list[tuple[socket.AddressFamily, tuple[Any, ...]]] = [
            (socket.AF_INET, ("127.0.0.1", port)),
        ]
        if socket.has_ipv6:
            targets.append((socket.AF_INET6, ("::1", port, 0, 0)))
        return targets
    try:
        ip = ipaddress.ip_address(cleaned)
    except ValueError as exc:
        raise OSError(f"Refusing non-numeric daemon host {host!r} for SSE stream.") from exc
    if isinstance(ip, ipaddress.IPv6Address):
        return [(socket.AF_INET6, (str(ip), port, 0, 0))]
    return [(socket.AF_INET, (str(ip), port))]


def _connect_numeric_stop_aware(
    host: str,
    port: int,
    *,
    timeout: float,
    stop: threading.Event,
    poll_s: float,
    source_address: tuple[str, int] | None = None,
) -> socket.socket:
    pending = list(_loopback_targets(host, port))
    deadline = time.monotonic() + timeout
    last_error: OSError | None = None
    while pending:
        next_pending: list[tuple[socket.AddressFamily, tuple[Any, ...]]] = []
        for family, sockaddr in pending:
            if stop.is_set():
                raise OSError("SSE connection cancelled by stop.")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out")
            sock: socket.socket | None = None
            try:
                sock = socket.socket(family, socket.SOCK_STREAM)
                sock.settimeout(min(poll_s, remaining))
                if source_address is not None:
                    sock.bind(source_address)
                sock.connect(sockaddr)
                sock.settimeout(timeout)
                return sock
            except TimeoutError as exc:
                last_error = exc
                if sock is not None:
                    sock.close()
                next_pending.append((family, sockaddr))
            except OSError as exc:
                last_error = exc
                if sock is not None:
                    sock.close()
        pending = next_pending
    if last_error is not None:
        raise last_error
    raise OSError("Unable to connect to loopback daemon.")


def _open_stop_aware(
    request: Request,
    timeout: float,
    *,
    stop: threading.Event,
    poll_s: float,
) -> Any:
    class _StopAwareHTTPConnection(http.client.HTTPConnection):
        def connect(self) -> None:
            raw_sock = _connect_numeric_stop_aware(
                self.host,
                self.port,
                timeout=timeout,
                stop=stop,
                poll_s=poll_s,
                source_address=getattr(self, "source_address", None),
            )
            self.sock = _StopAwareSocket(
                raw_sock,
                stop,
                idle_timeout_s=timeout,
                poll_s=poll_s,
            )

    class _StopAwareHTTPHandler(HTTPHandler):
        def http_open(self, req: Request) -> Any:
            return self.do_open(_StopAwareHTTPConnection, req)

    opener = build_opener(ProxyHandler({}), _StopAwareHTTPHandler())
    return opener.open(request, timeout=timeout)


def _attach_stop_aware_socket(
    response: Any,
    stop: threading.Event,
    *,
    idle_timeout_s: float,
    poll_s: float,
) -> None:
    fp = getattr(response, "fp", None)
    raw = getattr(fp, "raw", None)
    sock = getattr(raw, "_sock", None)
    if raw is not None and isinstance(sock, socket.socket):
        raw._sock = _StopAwareSocket(
            sock,
            stop,
            idle_timeout_s=idle_timeout_s,
            poll_s=poll_s,
        )


class _EventStream(Iterator[dict[str, Any]]):
    """Eagerly opened SSE stream that closes cleanly on stop, exhaustion, or explicit close."""

    def __init__(
        self,
        response: Any,
        stop: threading.Event,
        *,
        idle_timeout_s: float,
        poll_s: float,
    ) -> None:
        self._response = response
        self._stop = stop
        self._closed = False
        self._entered = False
        try:
            entered = response.__enter__()
            self._entered = True
            _attach_stop_aware_socket(
                entered,
                stop,
                idle_timeout_s=idle_timeout_s,
                poll_s=poll_s,
            )
            self._lines: Iterator[bytes] = iter(entered)
        except (OSError, http.client.HTTPException) as exc:
            self.close()
            if stop.is_set():
                self._lines = iter(())
                return
            raise DaemonUnavailable("The event stream closed.") from exc
        except BaseException:
            self.close()
            raise

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        try:
            if self._entered:
                self._response.__exit__(None, None, None)
            else:
                close_fn = getattr(self._response, "close", None)
                if callable(close_fn):
                    close_fn()
        except (OSError, http.client.HTTPException):
            pass

    def __iter__(self) -> Self:
        return self

    def __next__(self) -> dict[str, Any]:
        if self._closed or self._stop.is_set():
            self.close()
            raise StopIteration
        try:
            for raw in self._lines:
                if self._stop.is_set():
                    self.close()
                    raise StopIteration
                line = raw.decode("utf-8", errors="replace").strip()
                if not line.startswith("data:"):
                    continue
                try:
                    frame = json.loads(line[5:])
                except ValueError:
                    continue
                if isinstance(frame, dict):
                    return frame
        except (OSError, http.client.HTTPException) as exc:
            self.close()
            if self._stop.is_set():
                raise StopIteration from None
            raise DaemonUnavailable("The event stream closed.") from exc
        self.close()
        raise StopIteration


def _segment(value: str) -> str:
    return quote(value, safe="")


def _api_error(exc: HTTPError) -> ApiError:
    try:
        body = json.loads(exc.read())
    except (ValueError, http.client.HTTPException, OSError):
        body = {}
    if not isinstance(body, dict):
        body = {}
    recovery = body.get("recovery") or ""
    if not isinstance(recovery, str):
        recovery = json.dumps(recovery)
    message = str(body.get("error") or exc.reason)
    return ApiError(exc.code, str(body.get("code") or "http_error"), message, recovery)


__all__ = ["ApiError", "DaemonClient", "DaemonUnavailable"]
