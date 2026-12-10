"""DaemonClient against the real dashboard routes served on a loopback port."""

from __future__ import annotations

import http.client
import json
import os
import socket
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Self

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.actions import MAX_CSRF_DRAIN_BYTES
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.models import ActionResult
from refract.store.database import Database
from refract.tui import client as tui_client
from refract.tui.client import ApiError, DaemonClient, DaemonUnavailable


class Runtime(SimpleNamespace):
    async def cancel(self, job_id: str) -> ActionResult:
        self.cancelled.append(job_id)
        return ActionResult(success=True, job_id=job_id, state="cancelled")


def write_daemon_file(port: int, *, host: str = "127.0.0.1") -> None:
    home = Path(os.environ["REFRACT_HOME"])
    home.mkdir(parents=True, exist_ok=True)
    payload = {"token": "t", "host": host, "port": port, "pid": None}
    (home / "daemon.json").write_text(json.dumps(payload), encoding="utf-8")


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Runtime]:
    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-1",
        project_id=project.id,
        agent="consult",
        profile="base",
        prompt="hello",
        plan_json="{}",
        session="s",
    )
    asks = SimpleNamespace(get_pending=lambda _job_id: None)
    quota_calls: list[tuple[str, bool]] = []

    class FakeQuotas:
        def probing_enabled(self) -> bool:
            return False

        def read(self, provider: str, *, force: bool = False) -> dict[str, object]:
            quota_calls.append((provider, force))
            return {
                "id": provider,
                "label": provider.title(),
                "status": "disabled",
                "stale": False,
                "fetched_at": None,
                "hint": "Quota probes are off",
                "windows": [],
            }

    runtime = Runtime(
        database=db,
        ask_registry=asks,
        quotas=FakeQuotas(),
        quota_calls=quota_calls,
        cancelled=[],
    )
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    deadline = time.monotonic() + 10
    while not server.started:
        assert time.monotonic() < deadline, "uvicorn did not start"
        time.sleep(0.02)
    write_daemon_file(server.servers[0].sockets[0].getsockname()[1])
    try:
        yield runtime
    finally:
        server.should_exit = True
        thread.join(10)
        db.close()


def test_reads_jobs_from_the_daemon(daemon: Runtime) -> None:
    client = DaemonClient()
    assert [job["id"] for job in client.jobs()["jobs"]] == ["job-1"]
    assert client.jobs(state="succeeded")["jobs"] == []
    assert client.job("job-1")["prompt"] == "hello"


def test_reads_live_jobs_from_the_daemon(daemon: Runtime) -> None:
    db = daemon.database
    db.start_job("job-1")
    attempt_id = db.begin_attempt("job-1", "a", "initial")
    assert attempt_id is not None
    db.update_attempt_steps(attempt_id, [{"title": "Inspect", "status": "in_progress"}])
    db.append_stream("job-1", [{"kind": "text", "ts": 1000, "data": "working"}])
    db.create_job(
        job_id="job-2",
        project_id="p1",
        agent="consult",
        profile="base",
        prompt="queued",
        plan_json="{}",
        session="s",
    )

    body = DaemonClient().live()
    assert body.get("counts") == {"queued": 1, "running": 1}
    jobs = body.get("jobs") or []
    assert len(jobs) == 1
    assert jobs[0]["id"] == "job-1"
    assert jobs[0]["steps"] == [{"title": "Inspect", "status": "in_progress"}]
    assert jobs[0]["latest"][0]["kind"] == "text"
    assert jobs[0]["latest"][0]["text"] == "working"
    assert jobs[0]["pending_question"] is False


def test_post_with_dashboard_headers_passes_the_csrf_check(daemon: Runtime) -> None:
    reply = DaemonClient().cancel("job-1")
    assert reply == {"job_id": "job-1", "state": "cancelled", "success": True}
    assert daemon.cancelled == ["job-1"]


def test_origin_mismatch_is_rejected_with_403(daemon: Runtime) -> None:
    class WrongOrigin(DaemonClient):
        def origin(self) -> str:
            return "http://127.0.0.1:1"

    with pytest.raises(ApiError) as raised:
        WrongOrigin().cancel("job-1")
    assert (raised.value.status, raised.value.code) == (403, "csrf_rejected")
    assert daemon.cancelled == []


def _daemon_port() -> int:
    return json.loads((Path(os.environ["REFRACT_HOME"]) / "daemon.json").read_text("utf-8"))["port"]


def _raw_cancel_headers(content_length: int) -> bytes:
    """Request head of a cross-origin cancel POST, sent without its body."""
    lines = [
        "POST /dashboard/api/jobs/job-1/cancel HTTP/1.1",
        f"Host: 127.0.0.1:{_daemon_port()}",
        "Origin: http://127.0.0.1:1",
        "X-Refract-Dashboard: 1",
        "Content-Type: application/json",
        f"Content-Length: {content_length}",
        "Connection: close",
    ]
    return ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")


def _read_until_close(sock: socket.socket) -> bytes:
    chunks: list[bytes] = []
    try:
        while chunk := sock.recv(65536):
            chunks.append(chunk)
    except ConnectionError:
        pass
    return b"".join(chunks)


def _assert_csrf_rejection(reply: bytes) -> None:
    head, _, payload = reply.partition(b"\r\n\r\n")
    assert head.startswith(b"HTTP/1.1 403 ")
    assert json.loads(payload)["code"] == "csrf_rejected"


def test_cross_origin_post_waits_for_its_body_before_the_403(daemon: Runtime) -> None:
    body = b"{}"
    with socket.create_connection(("127.0.0.1", _daemon_port()), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(len(body)))
        sock.settimeout(0.3)
        with pytest.raises(TimeoutError):
            sock.recv(1)
        sock.settimeout(10)
        sock.sendall(body)
        _assert_csrf_rejection(_read_until_close(sock))
    assert daemon.cancelled == []


def test_cross_origin_post_with_a_body_over_the_drain_bound_still_gets_the_403(
    daemon: Runtime,
) -> None:
    declared_length = 4 * MAX_CSRF_DRAIN_BYTES
    with socket.create_connection(("127.0.0.1", _daemon_port()), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(declared_length))
        # Send only the bytes that the server reads, so it closes with no unread data and sends no RST.
        sock.sendall(b"x" * MAX_CSRF_DRAIN_BYTES)
        _assert_csrf_rejection(_read_until_close(sock))
    assert daemon.cancelled == []


def test_unknown_job_raises_api_error_with_code(daemon: Runtime) -> None:
    with pytest.raises(ApiError) as raised:
        DaemonClient().job("missing-job")
    assert (raised.value.status, raised.value.code) == (404, "unknown_job")
    assert raised.value.describe() == "unknown_job: Job not found"


def test_missing_daemon_file_means_unavailable() -> None:
    client = DaemonClient()
    assert client.endpoint() is None
    with pytest.raises(DaemonUnavailable):
        client.jobs()


def test_closed_port_means_unavailable(daemon: Runtime) -> None:
    write_daemon_file(1)
    with pytest.raises(DaemonUnavailable):
        DaemonClient().targets()


def test_events_yield_data_frames_and_stop_on_request(monkeypatch: pytest.MonkeyPatch) -> None:
    stop = threading.Event()
    lines = [
        b": ping\n",
        b'data: {"job_id":"j","kind":"state"}\n',
        b"\n",
        b"data: not json\n",
        b'data: {"job_id":"k","kind":"output"}\n',
    ]

    class Response:
        def __enter__(self) -> Iterator[bytes]:
            return iter(lines)

        def __exit__(self, *_: object) -> None:
            return None

    monkeypatch.setattr(DaemonClient, "_open", lambda *_args, **_kwargs: Response())
    frames = DaemonClient().events(stop)
    assert next(frames) == {"job_id": "j", "kind": "state"}
    stop.set()
    assert list(frames) == []


def test_events_turn_a_dropped_stream_into_unavailable(monkeypatch: pytest.MonkeyPatch) -> None:
    class Response:
        def __enter__(self) -> Iterator[bytes]:
            raise ConnectionResetError("reset")

        def __exit__(self, *_: object) -> None:
            return None

    monkeypatch.setattr(DaemonClient, "_open", lambda *_args, **_kwargs: Response())
    with pytest.raises(DaemonUnavailable):
        list(DaemonClient().events(threading.Event()))


def test_reads_overview_quotas_and_stats_with_explicit_tz_offset(daemon: Runtime) -> None:
    client = DaemonClient()

    overview = client.overview()
    assert overview["counts"] == {"running": 0, "queued": 1}
    assert [job["id"] for job in overview["active"]] == ["job-1"]

    quotas = client.quotas()
    assert quotas["probing"] is False
    assert [provider["id"] for provider in quotas["providers"]] == [
        "claude",
        "codex",
        "antigravity",
    ]
    assert sorted(daemon.quota_calls) == sorted(
        [("claude", False), ("codex", False), ("antigravity", False)]
    )

    stats = client.stats(days=30, tz_offset_minutes=420)
    assert stats["days"] == 30
    assert "work_delegated" in stats


def test_stats_uses_explicit_tz_offset_in_query_string(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[str, str]] = []

    def fake_json(
        _self: DaemonClient, method: str, path: str, body: dict[str, object] | None = None
    ) -> dict[str, object]:
        seen.append((method, path))
        return {"days": 30}

    monkeypatch.setattr(DaemonClient, "_json", fake_json)
    assert DaemonClient().stats(days=30, tz_offset_minutes=-300) == {"days": 30}
    assert seen == [("GET", "/dashboard/api/stats?days=30&tz_offset_minutes=-300")]


@pytest.mark.parametrize(
    "read_error",
    [
        TimeoutError("timed out"),
        http.client.IncompleteRead(b'{"partial":'),
        ConnectionResetError("connection reset"),
    ],
    ids=["timeout", "incomplete-read", "connection-reset"],
)
def test_json_body_read_errors_map_to_daemon_unavailable(
    monkeypatch: pytest.MonkeyPatch,
    read_error: Exception,
) -> None:
    class _BrokenBodyResponse:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_: object) -> None:
            return None

        def read(self) -> bytes:
            raise read_error

    monkeypatch.setattr(
        DaemonClient, "_open", lambda *_args, **_kwargs: _BrokenBodyResponse()
    )
    with pytest.raises(DaemonUnavailable):
        DaemonClient().overview()


@contextmanager
def _raw_sse_server(
    handler_fn: Callable[[BaseHTTPRequestHandler], None],
) -> Iterator[int]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            handler_fn(self)

        def log_message(self, format: str, *args: Any) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(
        target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
    )
    thread.start()
    try:
        yield server.server_port
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2.0)


def _write_chunk(handler: BaseHTTPRequestHandler, data: bytes) -> None:
    handler.wfile.write(f"{len(data):x}\r\n".encode("ascii") + data + b"\r\n")
    handler.wfile.flush()


def test_events_opens_subscription_eagerly_before_iterating() -> None:
    connected = threading.Event()
    release = threading.Event()

    def serve(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        connected.set()
        release.wait(timeout=5.0)
        _write_chunk(handler, b'data: {"job_id":"j1","kind":"terminal"}\n\n')
        handler.wfile.write(b"0\r\n\r\n")
        handler.wfile.flush()

    stop = threading.Event()
    with _raw_sse_server(serve) as port:
        write_daemon_file(port)
        stream = DaemonClient().events(stop)
        try:
            assert connected.wait(timeout=1.0), "events() must open the HTTP stream before next()"
            release.set()
            assert next(stream) == {"job_id": "j1", "kind": "terminal"}
        finally:
            stop.set()
            close = getattr(stream, "close", None)
            if callable(close):
                close()


def test_events_stops_promptly_on_idle_stream_sending_no_lines() -> None:
    connected = threading.Event()
    release = threading.Event()

    def serve(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        connected.set()
        release.wait(timeout=5.0)

    stop = threading.Event()
    frames: list[dict[str, Any]] = []
    errors: list[BaseException] = []

    def consume() -> None:
        try:
            frames.extend(DaemonClient().events(stop))
        except Exception as exc:  # noqa: BLE001 - capture unexpected stream error for assertion
            errors.append(exc)

    with _raw_sse_server(serve) as port:
        write_daemon_file(port)
        reader = threading.Thread(target=consume, daemon=True)
        reader.start()
        try:
            assert connected.wait(timeout=2.0)
            started = time.monotonic()
            stop.set()
            reader.join(timeout=1.0)
            elapsed = time.monotonic() - started
            assert not reader.is_alive(), "events() remained blocked on an idle stream after stop"
            assert elapsed < 1.0
            assert frames == []
            assert errors == []
        finally:
            stop.set()
            release.set()
            reader.join(timeout=2.0)


def test_events_survives_idle_polls_and_times_out_after_events_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    release = threading.Event()

    def serve_delayed(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        _write_chunk(handler, b": connected\n\n")
        time.sleep(0.18)
        _write_chunk(handler, b'data: {"job_id":"late","kind":"state"}\n\n')
        handler.wfile.write(b"0\r\n\r\n")
        handler.wfile.flush()

    monkeypatch.setattr(tui_client, "EVENTS_TIMEOUT_S", 1.0)
    monkeypatch.setattr(tui_client, "EVENTS_POLL_S", 0.05, raising=False)
    with _raw_sse_server(serve_delayed) as port:
        write_daemon_file(port)
        assert list(DaemonClient().events(threading.Event())) == [
            {"job_id": "late", "kind": "state"}
        ]

    def serve_silent(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        release.wait(timeout=5.0)

    monkeypatch.setattr(tui_client, "EVENTS_TIMEOUT_S", 0.2)
    monkeypatch.setattr(tui_client, "EVENTS_POLL_S", 0.05, raising=False)
    with _raw_sse_server(serve_silent) as port:
        write_daemon_file(port)
        try:
            with pytest.raises(DaemonUnavailable):
                list(DaemonClient().events(threading.Event()))
        finally:
            release.set()


def test_events_turns_truncated_chunked_stream_into_unavailable() -> None:
    def serve_truncated(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        _write_chunk(handler, b": connected\n\n")
        handler.wfile.write(b'40\r\ndata: {"job_id":"partial"')
        handler.wfile.flush()
        handler.close_connection = True

    with _raw_sse_server(serve_truncated) as port:
        write_daemon_file(port)
        with pytest.raises(DaemonUnavailable):
            list(DaemonClient().events(threading.Event()))


def test_events_stops_promptly_when_server_withholds_headers() -> None:
    accepted = threading.Event()
    release = threading.Event()

    def serve_silent_headers(_handler: BaseHTTPRequestHandler) -> None:
        accepted.set()
        release.wait(timeout=5.0)

    stop = threading.Event()
    frames: list[dict[str, Any]] = []
    errors: list[BaseException] = []

    def consume() -> None:
        try:
            frames.extend(DaemonClient().events(stop))
        except Exception as exc:  # noqa: BLE001 - capture unexpected stream error for assertion
            errors.append(exc)

    with _raw_sse_server(serve_silent_headers) as port:
        write_daemon_file(port)
        reader = threading.Thread(target=consume, daemon=True)
        reader.start()
        try:
            assert accepted.wait(timeout=2.0)
            started = time.monotonic()
            stop.set()
            reader.join(timeout=1.0)
            elapsed = time.monotonic() - started
            assert not reader.is_alive(), "events() remained blocked while headers were withheld"
            assert elapsed < 0.8
            assert frames == []
            assert errors == []
        finally:
            stop.set()
            release.set()
            reader.join(timeout=2.0)


def test_events_allows_slow_headers_and_still_times_out_when_stop_unset(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    hits = 0
    release = threading.Event()

    def serve_slow_headers(handler: BaseHTTPRequestHandler) -> None:
        nonlocal hits
        hits += 1
        time.sleep(0.18)
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        _write_chunk(handler, b'data: {"job_id":"slow-hdr","kind":"state"}\n\n')
        handler.wfile.write(b"0\r\n\r\n")
        handler.wfile.flush()

    monkeypatch.setattr(tui_client, "EVENTS_TIMEOUT_S", 1.0)
    monkeypatch.setattr(tui_client, "EVENTS_POLL_S", 0.05)
    with _raw_sse_server(serve_slow_headers) as port:
        write_daemon_file(port)
        assert list(DaemonClient().events(threading.Event())) == [
            {"job_id": "slow-hdr", "kind": "state"}
        ]
    assert hits == 1

    def serve_withheld(_handler: BaseHTTPRequestHandler) -> None:
        release.wait(timeout=5.0)

    monkeypatch.setattr(tui_client, "EVENTS_TIMEOUT_S", 0.2)
    monkeypatch.setattr(tui_client, "EVENTS_POLL_S", 0.05)
    with _raw_sse_server(serve_withheld) as port:
        write_daemon_file(port)
        try:
            with pytest.raises(DaemonUnavailable):
                list(DaemonClient().events(threading.Event()))
        finally:
            release.set()


def test_events_localhost_skips_getaddrinfo_and_stops_within_join_bound(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    accepted = threading.Event()
    release = threading.Event()

    def serve_frame(handler: BaseHTTPRequestHandler) -> None:
        handler.send_response(200)
        handler.send_header("Content-Type", "text/event-stream")
        handler.send_header("Transfer-Encoding", "chunked")
        handler.end_headers()
        _write_chunk(handler, b'data: {"job_id":"local","kind":"state"}\n\n')
        handler.wfile.write(b"0\r\n\r\n")
        handler.wfile.flush()

    def forbid_getaddrinfo(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("SSE setup must not call socket.getaddrinfo")

    with _raw_sse_server(serve_frame) as port:
        write_daemon_file(port, host="localhost")
        monkeypatch.setattr(socket, "getaddrinfo", forbid_getaddrinfo)
        assert list(DaemonClient().events(threading.Event())) == [
            {"job_id": "local", "kind": "state"}
        ]

    def serve_silent(_handler: BaseHTTPRequestHandler) -> None:
        accepted.set()
        release.wait(timeout=5.0)

    stop = threading.Event()
    errors: list[BaseException] = []

    def consume() -> None:
        try:
            list(DaemonClient().events(stop))
        except Exception as exc:  # noqa: BLE001 - capture unexpected stream error for assertion
            errors.append(exc)

    with _raw_sse_server(serve_silent) as port:
        write_daemon_file(port, host="localhost")
        reader = threading.Thread(target=consume, daemon=True)
        reader.start()
        try:
            assert accepted.wait(timeout=2.0)
            started = time.monotonic()
            stop.set()
            reader.join(timeout=1.0)
            elapsed = time.monotonic() - started
            assert not reader.is_alive()
            assert elapsed < 0.8
            assert errors == []
        finally:
            stop.set()
            release.set()
            reader.join(timeout=2.0)


def test_events_localhost_falls_back_to_ipv6_loopback_without_getaddrinfo(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if not socket.has_ipv6:
        pytest.skip("IPv6 not supported on this platform")

    class IPv6ThreadingHTTPServer(ThreadingHTTPServer):
        address_family = socket.AF_INET6

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            _write_chunk(self, b'data: {"job_id":"v6","kind":"state"}\n\n')
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()

        def log_message(self, format: str, *args: Any) -> None:
            return

    try:
        server = IPv6ThreadingHTTPServer(("::1", 0), Handler)
    except OSError:
        pytest.skip("IPv6 loopback ::1 unavailable in this environment")
    server.daemon_threads = True
    thread = threading.Thread(
        target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
    )
    thread.start()

    def forbid_getaddrinfo(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("SSE setup must not call socket.getaddrinfo")

    try:
        write_daemon_file(server.server_port, host="localhost")
        monkeypatch.setattr(socket, "getaddrinfo", forbid_getaddrinfo)
        assert list(DaemonClient().events(threading.Event())) == [
            {"job_id": "v6", "kind": "state"}
        ]
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2.0)


def test_events_localhost_ipv4_timeout_falls_back_to_ipv6_within_deadline(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if not socket.has_ipv6:
        pytest.skip("IPv6 not supported on this platform")

    class IPv6ThreadingHTTPServer(ThreadingHTTPServer):
        address_family = socket.AF_INET6

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            _write_chunk(handler=self, data=b'data: {"job_id":"v6-fallback","kind":"state"}\n\n')
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()

        def log_message(self, format: str, *args: Any) -> None:
            return

    try:
        server = IPv6ThreadingHTTPServer(("::1", 0), Handler)
    except OSError:
        pytest.skip("IPv6 loopback ::1 unavailable in this environment")
    server.daemon_threads = True
    thread = threading.Thread(
        target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
    )
    thread.start()

    ipv4_timeouts = 0
    real_socket = socket.socket

    class TimingOutIPv4Socket(real_socket):
        def connect(self, address: Any) -> None:
            nonlocal ipv4_timeouts
            if self.family == socket.AF_INET:
                ipv4_timeouts += 1
                timeout = self.gettimeout()
                time.sleep(timeout if timeout is not None else 0.05)
                raise TimeoutError("simulated IPv4 connect timeout")
            super().connect(address)

    def forbid_getaddrinfo(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("SSE setup must not call socket.getaddrinfo")

    monkeypatch.setattr(tui_client, "EVENTS_TIMEOUT_S", 1.0)
    monkeypatch.setattr(tui_client, "EVENTS_POLL_S", 0.05)
    monkeypatch.setattr(tui_client.socket, "socket", TimingOutIPv4Socket)
    monkeypatch.setattr(socket, "getaddrinfo", forbid_getaddrinfo)
    try:
        write_daemon_file(server.server_port, host="localhost")
        started = time.monotonic()
        frames = list(DaemonClient().events(threading.Event()))
        elapsed = time.monotonic() - started
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2.0)

    assert ipv4_timeouts >= 1
    assert elapsed < 0.8
    assert frames == [{"job_id": "v6-fallback", "kind": "state"}]
