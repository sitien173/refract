"""A rejected cross-origin dashboard POST drains its body before the 403, over a real socket."""

from __future__ import annotations

import json
import socket
import threading
import time
from collections.abc import Iterator
from pathlib import Path
from types import SimpleNamespace

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.actions import MAX_CSRF_DRAIN_BYTES
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.models import ActionResult
from refract.store.database import Database
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import (
    ContractDaemon,
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


class Runtime(SimpleNamespace):
    async def cancel(self, job_id: str) -> ActionResult:
        self.cancelled.append(job_id)
        return ActionResult(success=True, job_id=job_id, state="cancelled")


@pytest.fixture
def fake_daemon(tmp_path: Path) -> Iterator[tuple[Runtime, int]]:
    db = Database(tmp_path / "refract.db")
    runtime = Runtime(database=db, cancelled=[])
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    deadline = time.monotonic() + 10
    while not server.started:
        assert time.monotonic() < deadline, "uvicorn did not start"
        time.sleep(0.02)
    try:
        yield runtime, server.servers[0].sockets[0].getsockname()[1]
    finally:
        server.should_exit = True
        thread.join(10)
        db.close()


def _raw_cancel_headers(port: int, content_length: int) -> bytes:
    """Request head of a cross-origin cancel POST, sent without its body."""
    lines = [
        "POST /dashboard/api/jobs/job-1/cancel HTTP/1.1",
        f"Host: 127.0.0.1:{port}",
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


@pytest.mark.python_only
def test_cross_origin_post_waits_for_its_body_before_the_403(fake_daemon: tuple[Runtime, int]) -> None:
    runtime, port = fake_daemon
    body = b"{}"
    with socket.create_connection(("127.0.0.1", port), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(port, len(body)))
        sock.settimeout(0.3)
        with pytest.raises(TimeoutError):
            sock.recv(1)
        sock.settimeout(10)
        sock.sendall(body)
        _assert_csrf_rejection(_read_until_close(sock))
    assert runtime.cancelled == []


@pytest.mark.python_only
def test_cross_origin_post_with_a_body_over_the_drain_bound_still_gets_the_403(
    fake_daemon: tuple[Runtime, int],
) -> None:
    runtime, port = fake_daemon
    declared_length = 4 * MAX_CSRF_DRAIN_BYTES
    with socket.create_connection(("127.0.0.1", port), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(port, declared_length))
        # Send only the bytes that the server reads, so it closes with no unread data and sends no RST.
        sock.sendall(b"x" * MAX_CSRF_DRAIN_BYTES)
        _assert_csrf_rejection(_read_until_close(sock))
    assert runtime.cancelled == []


def _raw_cancel_head(port: int, content_length: int) -> bytes:
    return _raw_cancel_headers(port, content_length)


def test_daemon_cross_origin_post_waits_for_its_body_before_the_403(daemon: ContractDaemon) -> None:
    body = b"{}"
    with socket.create_connection(("127.0.0.1", daemon.port), timeout=10) as sock:
        sock.sendall(_raw_cancel_head(daemon.port, len(body)))
        sock.settimeout(0.3)
        with pytest.raises(TimeoutError):
            sock.recv(1)
        sock.settimeout(10)
        sock.sendall(body)
        _assert_csrf_rejection(_read_until_close(sock))


def test_daemon_cross_origin_post_over_the_drain_bound_still_gets_the_403(daemon: ContractDaemon) -> None:
    # 64 KiB is the drain bound of the daemon. Send only the bytes that it reads, so it closes with no unread data.
    with socket.create_connection(("127.0.0.1", daemon.port), timeout=10) as sock:
        sock.sendall(_raw_cancel_head(daemon.port, 4 * 64 * 1024))
        sock.sendall(b"x" * (64 * 1024))
        _assert_csrf_rejection(_read_until_close(sock))
