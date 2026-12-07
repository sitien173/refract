"""HTTP client for the loopback dashboard API of the Refract daemon."""

from __future__ import annotations

import json
import threading
from collections.abc import Iterator
from datetime import datetime
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import Request

from refract import daemon_control

API = "/dashboard/api"
DASHBOARD_HEADER = "X-Refract-Dashboard"
TIMEOUT_S = 5.0
EVENTS_TIMEOUT_S = 30.0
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
            return daemon_control.open_direct(request, timeout)
        except HTTPError as exc:
            raise _api_error(exc) from exc
        except (URLError, OSError) as exc:
            raise DaemonUnavailable("Cannot reach the Refract daemon.") from exc

    def _json(self, method: str, path: str, body: dict[str, Any] | None = None) -> Any:
        with self._open(method, path, body) as response:
            raw = response.read()
        try:
            return json.loads(raw)
        except ValueError as exc:
            raise ApiError(
                200, "invalid_response", "The daemon sent a reply that is not JSON."
            ) from exc

    def project_roots(self) -> list[Path] | None:
        """Known project roots from the jobs filter options, or None when the daemon cannot say."""
        try:
            page = self._json("GET", f"{API}/jobs?limit=1")
            return [Path(project["root"]) for project in page["options"]["projects"]]
        except (DaemonUnavailable, ApiError, KeyError, TypeError):
            return None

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

    def stats(self, days: int = 7) -> dict[str, Any]:
        offset = datetime.now().astimezone().utcoffset()
        minutes = int(offset.total_seconds() // 60) if offset is not None else 0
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
        """Yield each SSE data frame until the stream ends or `stop` is set.

        A read timeout or a dropped stream raises DaemonUnavailable.
        """
        try:
            with self._open("GET", f"{API}/events", timeout=EVENTS_TIMEOUT_S) as response:
                for raw in response:
                    if stop.is_set():
                        return
                    line = raw.decode("utf-8", errors="replace").strip()
                    if not line.startswith("data:"):
                        continue
                    try:
                        frame = json.loads(line[5:])
                    except ValueError:
                        continue
                    if isinstance(frame, dict):
                        yield frame
        except OSError as exc:
            raise DaemonUnavailable("The event stream closed.") from exc


def _segment(value: str) -> str:
    return quote(value, safe="")


def _api_error(exc: HTTPError) -> ApiError:
    try:
        body = json.loads(exc.read())
    except (ValueError, OSError):
        body = {}
    if not isinstance(body, dict):
        body = {}
    recovery = body.get("recovery") or ""
    if not isinstance(recovery, str):
        recovery = json.dumps(recovery)
    message = str(body.get("error") or exc.reason)
    return ApiError(exc.code, str(body.get("code") or "http_error"), message, recovery)


__all__ = ["ApiError", "DaemonClient", "DaemonUnavailable"]
