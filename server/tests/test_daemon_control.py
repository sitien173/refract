from __future__ import annotations

import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Self
from urllib.error import HTTPError, URLError

import pytest

from refract import daemon_control
from refract.daemon_control import ShutdownFailure
from refract.runner import processes
from tests.contract.conftest import ContractDaemon
from tests.harness import process_group_kwargs, refract_command
from tests.test_board_cli import FakeDaemon, Result, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    return tmp_path


def write_daemon(home: Path, payload: Any) -> None:
    (home / "daemon.json").write_text(payload if isinstance(payload, str) else json.dumps(payload))


@pytest.mark.python_only
@pytest.mark.parametrize("port", [1, 8765, 65535])
def test_read_daemon_file_valid(home: Path, port: int) -> None:
    write_daemon(home, {"token": "t", "host": "127.0.0.1", "port": port, "pid": 123})
    assert daemon_control.read_daemon_file() == ("t", "127.0.0.1", port, 123)


@pytest.mark.python_only
@pytest.mark.parametrize("pid", [None, "123", True, 1.5])
def test_read_daemon_file_invalid_pid_becomes_none(home: Path, pid: Any) -> None:
    write_daemon(home, {"token": "t", "host": "127.0.0.1", "port": 8765, "pid": pid})
    assert daemon_control.read_daemon_file() == ("t", "127.0.0.1", 8765, None)


@pytest.mark.python_only
def test_read_daemon_file_missing(home: Path) -> None:
    assert daemon_control.read_daemon_file() is None


@pytest.mark.python_only
def test_read_daemon_file_missing_pid(home: Path) -> None:
    write_daemon(home, {"token": "t", "host": "127.0.0.1", "port": 8765})
    assert daemon_control.read_daemon_file() == ("t", "127.0.0.1", 8765, None)


@pytest.mark.python_only
@pytest.mark.parametrize(
    "payload",
    [
        "{not json",
        [],
        "null",
        {"host": "127.0.0.1", "port": 1},
        {"token": "", "host": "127.0.0.1", "port": 1},
        {"token": "t", "port": 1},
        {"token": "t", "host": "127.0.0.1"},
        {"token": "t", "host": "127.0.0.1", "port": True},
        {"token": "t", "host": "127.0.0.1", "port": 0},
        {"token": "t", "host": "127.0.0.1", "port": 65536},
        {"token": "t", "host": "127.0.0.1", "port": "80"},
    ],
)
def test_read_daemon_file_rejects_invalid(home: Path, payload: Any) -> None:
    write_daemon(home, payload)
    assert daemon_control.read_daemon_file() is None


@pytest.mark.python_only
def test_read_daemon_endpoint_reads_host_and_port_without_token(home: Path) -> None:
    write_daemon(home, {"host": "127.0.0.1", "port": 8765})
    assert daemon_control.read_daemon_endpoint() == ("127.0.0.1", 8765)


@pytest.mark.python_only
def test_read_daemon_endpoint_never_accesses_token_key(
    home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    class _TokenForbiddingDict(dict[str, Any]):
        def __getitem__(self, key: str) -> Any:
            if key == "token":
                raise AssertionError("token key must never be accessed")
            return super().__getitem__(key)

        def get(self, key: str, default: Any = None) -> Any:
            if key == "token":
                raise AssertionError("token key must never be accessed")
            return super().get(key, default)

    write_daemon(home, {"token": "secret", "host": "127.0.0.1", "port": 8765})
    real_loads = json.loads
    monkeypatch.setattr(
        daemon_control.json,
        "loads",
        lambda text: _TokenForbiddingDict(real_loads(text)),
    )
    assert daemon_control.read_daemon_endpoint() == ("127.0.0.1", 8765)


@pytest.mark.python_only
@pytest.mark.parametrize(
    "payload",
    [
        "{not json",
        [],
        "null",
        {"port": 8765},
        {"host": "", "port": 8765},
        {"host": "127.0.0.1"},
        {"host": "127.0.0.1", "port": True},
        {"host": "127.0.0.1", "port": 0},
        {"host": "127.0.0.1", "port": 65536},
        {"host": "127.0.0.1", "port": "8765"},
    ],
)
def test_read_daemon_endpoint_rejects_invalid(home: Path, payload: Any) -> None:
    write_daemon(home, payload)
    assert daemon_control.read_daemon_endpoint() is None


def fake_open(monkeypatch: pytest.MonkeyPatch, *, raises: Exception | None = None, reply: bytes = b"") -> list[Any]:
    seen: list[Any] = []

    class Response:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_: object) -> None:
            return None

        def read(self, size: int) -> bytes:
            return reply[:size]

    def fake(request: Any, timeout: float) -> Response:
        seen.append((request, timeout))
        if raises is not None:
            raise raises
        return Response()

    monkeypatch.setattr(daemon_control, "open_direct", fake)
    return seen


@pytest.mark.python_only
def test_post_shutdown_returns_reply_and_sends_bearer(monkeypatch: pytest.MonkeyPatch) -> None:
    seen = fake_open(monkeypatch, reply=b'{"stopping": true}')
    assert daemon_control.post_shutdown("tok", "::1", 9, 3.0) == b'{"stopping": true}'
    [(request, timeout)] = seen
    assert request.full_url == "http://[::1]:9/dashboard/api/shutdown"
    assert request.get_method() == "POST"
    assert request.get_header("Authorization") == "Bearer tok"
    assert request.data == b""
    assert request.get_header("Content-type") is None
    assert timeout == 3.0


@pytest.mark.python_only
def test_post_shutdown_connects_to_loopback_for_wildcard_bind_host(monkeypatch: pytest.MonkeyPatch) -> None:
    seen = fake_open(monkeypatch)
    daemon_control.post_shutdown("tok", "::", 9, 3.0)
    [(request, _timeout)] = seen
    assert request.full_url == "http://[::1]:9/dashboard/api/shutdown"


@pytest.mark.python_only
def test_post_shutdown_force_sends_json_body(monkeypatch: pytest.MonkeyPatch) -> None:
    seen = fake_open(monkeypatch)
    daemon_control.post_shutdown("tok", "127.0.0.1", 9, 3.0, force=True)
    [(request, _timeout)] = seen
    assert request.data == b'{"force": true}'
    assert request.get_header("Content-type") == "application/json"


@pytest.mark.python_only
def test_post_shutdown_connection_refused_returns_true(monkeypatch: pytest.MonkeyPatch) -> None:
    fake_open(monkeypatch, raises=URLError(ConnectionRefusedError()))
    assert daemon_control.post_shutdown("t", "127.0.0.1", 1, 1.0) is True


@pytest.mark.python_only
@pytest.mark.parametrize("code", [401, 404, 503])
def test_post_shutdown_reports_http_error(monkeypatch: pytest.MonkeyPatch, code: int) -> None:
    fake_open(monkeypatch, raises=HTTPError("u", code, "m", None, None))  # type: ignore[arg-type]
    assert daemon_control.post_shutdown("t", "127.0.0.1", 1, 1.0) == ShutdownFailure("http", code)


@pytest.mark.python_only
def test_post_shutdown_reports_timeout(monkeypatch: pytest.MonkeyPatch) -> None:
    fake_open(monkeypatch, raises=URLError(TimeoutError()))
    assert daemon_control.post_shutdown("t", "127.0.0.1", 1, 1.0) == ShutdownFailure("timeout")


@pytest.mark.python_only
def test_post_shutdown_reports_other_os_error(monkeypatch: pytest.MonkeyPatch) -> None:
    fake_open(monkeypatch, raises=OSError("boom"))
    assert daemon_control.post_shutdown("t", "127.0.0.1", 1, 1.0) == ShutdownFailure("unreachable")


@pytest.mark.python_only
@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        (b'{"stopping": true, "running": 0, "queued": 0}', (True, 0, 0)),
        (b'{"stopping": false, "running": 2, "queued": 3}', (False, 2, 3)),
        (b"not json", None),
        (b"[]", None),
        (b'{"running": 0, "queued": 0}', None),
        (b'{"stopping": 1, "running": 0, "queued": 0}', None),
        (b'{"stopping": true, "running": -1, "queued": 0}', None),
        (b'{"stopping": true, "running": true, "queued": 0}', None),
        (b'{"stopping": true, "running": 0}', None),
    ],
)
def test_shutdown_reply(raw: bytes, expected: tuple[bool, int, int] | None) -> None:
    assert daemon_control.shutdown_reply(raw) == expected


@pytest.mark.python_only
def test_wait_for_stop_succeeds_when_file_gone_and_port_closed(home: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(daemon_control, "port_open", lambda _h, _p: False)
    assert daemon_control.wait_for_stop("127.0.0.1", 1, 1.0, 0.01) is True


@pytest.mark.python_only
def test_wait_for_stop_waits_for_the_file_to_clear(home: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    write_daemon(home, {})
    monkeypatch.setattr(daemon_control, "port_open", lambda _h, _p: False)
    monkeypatch.setattr(daemon_control.time, "sleep", lambda _s: (home / "daemon.json").unlink(missing_ok=True))
    assert daemon_control.wait_for_stop("127.0.0.1", 1, 5.0, 0.01) is True


@pytest.mark.python_only
def test_wait_for_stop_times_out(home: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(daemon_control, "port_open", lambda _h, _p: True)
    assert daemon_control.wait_for_stop("127.0.0.1", 1, 0.05, 0.01) is False


@pytest.mark.python_only
def test_wait_until_answers() -> None:
    answers = iter([False, False, True])
    assert daemon_control.wait_until_answers("h", 1, 5.0, 0.01, lambda _h, _p: next(answers)) is True
    assert daemon_control.wait_until_answers("h", 1, 0.05, 0.01, lambda _h, _p: False) is False


@pytest.mark.python_only
def test_wait_until_answers_uses_current_default(monkeypatch: pytest.MonkeyPatch) -> None:
    answers = iter([False, True])
    monkeypatch.setattr(daemon_control, "daemon_answers", lambda _h, _p: next(answers))
    assert daemon_control.wait_until_answers("h", 1, 1.0, 0.01) is True


@pytest.mark.python_only
def test_daemon_answers_treats_http_error_as_running(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        daemon_control, "open_direct",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(HTTPError("u", 404, "missing", {}, None)),
    )
    assert daemon_control.daemon_answers("example", 12) is True


@pytest.mark.python_only
def test_daemon_answers_connects_to_loopback_for_wildcard_bind_host(monkeypatch: pytest.MonkeyPatch) -> None:
    seen = fake_open(monkeypatch)
    assert daemon_control.daemon_answers("0.0.0.0", 12) is True
    assert seen == [("http://127.0.0.1:12/mcp", 2)]


@pytest.mark.python_only
def test_port_open_connects_to_loopback_for_wildcard_bind_host(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[str, int]] = []

    def refuse(address: tuple[str, int], timeout: float) -> None:
        seen.append(address)
        raise ConnectionRefusedError

    monkeypatch.setattr(daemon_control.socket, "create_connection", refuse)
    assert daemon_control.port_open("0.0.0.0", 12) is False
    assert daemon_control.port_open("[::]", 12) is False
    assert seen == [("127.0.0.1", 12), ("::1", 12)]


@pytest.mark.python_only
def test_daemon_answers_returns_false_when_unreachable(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        daemon_control, "open_direct",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(URLError("offline")),
    )
    assert daemon_control.daemon_answers("example", 12) is False


@pytest.mark.python_only
def test_detached_kwargs_on_posix(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(processes.os, "name", "posix")
    assert processes.process_group_kwargs() == {"start_new_session": True}
    assert processes.detached_kwargs() == {"start_new_session": True}


@pytest.mark.python_only
def test_windows_process_kwargs_use_a_hidden_console_not_detached_process(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(processes.os, "name", "nt")
    monkeypatch.setattr(processes.subprocess, "CREATE_NEW_PROCESS_GROUP", 0x200, raising=False)
    monkeypatch.setattr(processes.subprocess, "DETACHED_PROCESS", 0x8, raising=False)
    assert processes.CREATE_NO_WINDOW == 0x08000000
    assert processes.process_group_kwargs() == {"creationflags": 0x200 | 0x08000000}
    assert processes.detached_kwargs() == {"creationflags": 0x200 | 0x08000000}


@pytest.mark.python_only
def test_spawn_serve_starts_detached_process_on_posix(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[tuple[Any, ...], dict[str, Any]]] = []
    monkeypatch.setattr(processes.os, "name", "posix")
    monkeypatch.setattr(daemon_control.shutil, "which", lambda _name: "/bin/refract")
    monkeypatch.setattr(daemon_control.subprocess, "Popen", lambda *args, **kwargs: seen.append((args, kwargs)))
    daemon_control.spawn_serve()
    assert seen[0][0] == (["/bin/refract", "serve"],)
    assert seen[0][1]["start_new_session"] is True
    assert "creationflags" not in seen[0][1]
    assert seen[0][1]["stdin"] is daemon_control.subprocess.DEVNULL
    assert seen[0][1]["stdout"] is daemon_control.subprocess.DEVNULL
    assert seen[0][1]["stderr"] is daemon_control.subprocess.DEVNULL


@pytest.mark.python_only
def test_spawn_serve_starts_detached_process_on_windows(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[tuple[Any, ...], dict[str, Any]]] = []
    monkeypatch.setattr(processes.os, "name", "nt")
    monkeypatch.setattr(processes.subprocess, "CREATE_NEW_PROCESS_GROUP", 0x200, raising=False)
    monkeypatch.setattr(processes.subprocess, "DETACHED_PROCESS", 0x8, raising=False)
    monkeypatch.setattr(daemon_control.shutil, "which", lambda _name: "C:\\refract.exe")
    monkeypatch.setattr(daemon_control.subprocess, "Popen", lambda *args, **kwargs: seen.append((args, kwargs)))
    daemon_control.spawn_serve()
    assert seen[0][0] == (["C:\\refract.exe", "serve"],)
    assert seen[0][1]["creationflags"] == 0x200 | 0x08000000
    assert "start_new_session" not in seen[0][1]
    assert seen[0][1]["stdin"] is daemon_control.subprocess.DEVNULL
    assert seen[0][1]["stdout"] is daemon_control.subprocess.DEVNULL
    assert seen[0][1]["stderr"] is daemon_control.subprocess.DEVNULL


@pytest.mark.python_only
def test_configured_endpoint_reads_valid_config(home: Path) -> None:
    (home / "config.toml").write_text('[daemon]\nhost = "::1"\nport = 1234\n', encoding="utf-8")
    assert daemon_control.configured_endpoint() == ("::1", 1234)


@pytest.mark.python_only
@pytest.mark.parametrize(("host", "port", "expected"), [("localhost", 80, "localhost:80"), ("::1", 80, "[::1]:80")])
def test_netloc_formats_host_and_port(host: str, port: int, expected: str) -> None:
    assert daemon_control.netloc(host, port) == expected


@pytest.mark.python_only
@pytest.mark.parametrize(
    ("host", "expected"),
    [
        ("0.0.0.0", "127.0.0.1"),
        ("::", "::1"),
        ("[::]", "::1"),
        ("127.0.0.1", "127.0.0.1"),
        ("::1", "::1"),
        ("localhost", "localhost"),
        ("192.168.1.5", "192.168.1.5"),
        ("fe80::1", "fe80::1"),
    ],
)
def test_connect_host_maps_only_wildcard_addresses_to_loopback(host: str, expected: str) -> None:
    assert daemon_control.connect_host(host) == expected


@pytest.mark.python_only
@pytest.mark.parametrize(("value", "expected"), [(0, 0), (3, 3), (-1, None), (True, None), ("2", None)])
def test_count_accepts_nonnegative_integers_only(value: Any, expected: int | None) -> None:
    assert daemon_control.count(value) == expected


# Black-box cases through the command line under test


def _config(home: Path, port: int) -> None:
    (home / "config.toml").write_text(
        f'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\nport = {port}\n\n'
        '[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nworker = "primary"\n',
        encoding="utf-8",
    )


def _stop(home: Path, *argv: str) -> Result:
    return run_cli("stop", *argv, env={"REFRACT_HOME": str(home)})


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


@pytest.mark.parametrize(
    ("status", "reply", "code", "message"),
    [
        (200, {"stopping": False, "running": 2, "queued": 3}, 1, "Refused: 2 running, 3 queued job(s)."),
        (401, {}, 1, "Failed: the daemon rejected shutdown (HTTP 401)."),
        (503, {}, 1, "Failed: the daemon rejected shutdown (HTTP 503)."),
        (200, b"nope", 1, "Failed: the daemon sent an unreadable shutdown reply."),
    ],
    ids=["busy", "http-401", "http-503", "unreadable"],
)
def test_stop_reports_the_reply_of_the_daemon(home: Path, daemon: FakeDaemon, status, reply, code, message) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})
    daemon.reply = lambda _request: (status, reply)
    result = _stop(home)
    assert (result.code, result.out) == (code, message + "\n")
    [request] = daemon.requests
    assert (request.method, request.path, request.headers["authorization"]) == ("POST", "/dashboard/api/shutdown", "Bearer tok")
    assert request.body == b""


@pytest.mark.parametrize(
    ("argv", "body", "message"),
    [
        ((), b"", "Stopped the Refract daemon."),
        (("--force",), b'{"force": true}', "Stopped the Refract daemon. Forced stop: 2 running, 3 queued job(s)."),
    ],
    ids=["idle", "forced"],
)
def test_stop_waits_for_the_daemon_to_leave(home: Path, daemon: FakeDaemon, argv, body, message) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})

    def leave() -> None:
        (home / "daemon.json").unlink()
        daemon.close()

    def reply(_request):
        threading.Timer(0.3, leave).start()
        return 200, {"stopping": True, "running": 2, "queued": 3}

    daemon.reply = reply
    result = _stop(home, *argv)
    assert (result.code, result.out) == (0, message + "\n")
    assert daemon.requests[0].body == body


def test_stop_without_a_daemon_file(home: Path, daemon: FakeDaemon) -> None:
    _config(home, _free_port())
    assert (_stop(home).code, _stop(home).out) == (0, "Refract daemon is not running.\n")
    _config(home, daemon.port)
    result = _stop(home)
    assert (result.code, result.out) == (1, "Cannot stop the Refract daemon automatically. Stop it manually.\n")


def test_stop_with_a_stale_daemon_file(home: Path) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": _free_port()})
    result = _stop(home)
    assert (result.code, result.out) == (0, "Refract daemon is not running.\n")


def _running(pid: int) -> bool:
    if sys.platform != "win32":
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        return True
    listed = subprocess.run(
        ["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"], capture_output=True, check=True,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    return f'"{pid}"'.encode() in listed.stdout


def _until(done: Callable[[], bool], wait_s: float = 45.0) -> bool:
    deadline = time.monotonic() + wait_s
    while not done():
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.1)
    return True


@contextmanager
def _served(tmp_path: Path, token: str | None) -> Iterator[tuple[ContractDaemon, subprocess.Popen[bytes], int]]:
    """A `refract serve` under test, the process that started it, and the pid that it wrote to daemon.json."""
    contract = ContractDaemon(tmp_path)
    env = contract.env()
    env.pop("REFRACT_TOKEN", None)
    if token is not None:
        env["REFRACT_TOKEN"] = token
    daemon_file = contract.home / "daemon.json"
    pid: int | None = None
    with contract.log_file.open("ab") as log:
        parent = subprocess.Popen(
            [*refract_command(), "serve", "--log-file", "-"], env=env, stdout=log, stderr=subprocess.STDOUT,
            **process_group_kwargs(),
        )
    try:
        def ready() -> bool:
            assert parent.poll() is None, contract.log_file.read_text(errors="replace")
            return daemon_file.exists() and daemon_control.port_open("127.0.0.1", contract.port)

        assert _until(ready)
        pid = int(json.loads(daemon_file.read_text())["pid"])
        yield contract, parent, pid
    finally:
        if parent.poll() is None:
            parent.kill()
            parent.wait()
        if pid is not None and _running(pid):
            os.kill(pid, signal.SIGTERM)


@pytest.mark.parametrize("token", [None, "a-token-from-the-environment"], ids=["plain", "with-token"])
def test_stop_leaves_no_daemon_process(tmp_path: Path, token: str | None) -> None:
    with _served(tmp_path, token) as (contract, parent, pid):
        env = contract.env()
        if token is not None:
            env["REFRACT_TOKEN"] = token
        result = run_cli("stop", env=env)
        assert (result.code, result.out) == (0, "Stopped the Refract daemon.\n"), result.err
        parent.wait(timeout=45)
        assert _until(lambda: not _running(pid))


def test_a_forced_kill_of_the_serve_process_leaves_no_daemon(tmp_path: Path) -> None:
    with _served(tmp_path, "a-token-from-the-environment") as (contract, parent, pid):
        parent.kill()
        parent.wait(timeout=45)
        assert _until(lambda: not _running(pid), 15.0)
        assert not daemon_control.port_open("127.0.0.1", contract.port)


def test_a_second_serve_on_the_home_of_a_python_daemon_exits_with_the_python_error(tmp_path: Path) -> None:
    contract = ContractDaemon(tmp_path)
    with pytest.MonkeyPatch.context() as patched:
        # The first daemon is always the Python one.
        patched.delenv("REFRACT_BIN", raising=False)
        contract.start()
    try:
        result = run_cli("serve", "--log-file", "-", env=contract.env())
        assert result.code == 1
        assert f"error while attempting to bind on address ('127.0.0.1', {contract.port})" in result.err
    finally:
        contract.stop()
