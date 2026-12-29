"""A rejected cross-origin dashboard POST drains its body before the 403, over a real socket."""

from __future__ import annotations

import json
import socket

import pytest

from tests.contract import conftest as contract_conftest
from tests.contract.conftest import ContractDaemon

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.workerless_daemon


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


def test_daemon_cross_origin_post_waits_for_its_body_before_the_403(daemon: ContractDaemon) -> None:
    body = b"{}"
    with socket.create_connection(("127.0.0.1", daemon.port), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(daemon.port, len(body)))
        sock.settimeout(0.3)
        with pytest.raises(TimeoutError):
            sock.recv(1)
        sock.settimeout(10)
        sock.sendall(body)
        _assert_csrf_rejection(_read_until_close(sock))


def test_daemon_cross_origin_post_over_the_drain_bound_still_gets_the_403(daemon: ContractDaemon) -> None:
    # 64 KiB is the drain bound of the daemon. Send only the bytes that it reads, so it closes with no unread data.
    with socket.create_connection(("127.0.0.1", daemon.port), timeout=10) as sock:
        sock.sendall(_raw_cancel_headers(daemon.port, 4 * 64 * 1024))
        sock.sendall(b"x" * (64 * 1024))
        _assert_csrf_rejection(_read_until_close(sock))
