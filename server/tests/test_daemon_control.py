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
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon, _install_refract_launcher
from tests.harness import process_group_kwargs, refract_command
from tests.launchers import install_launcher
from tests.test_board_cli import HOST_TOKEN, FakeDaemon, Result, bb_host_job, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    return tmp_path


def write_daemon(home: Path, payload: Any) -> None:
    (home / "daemon.json").write_text(payload if isinstance(payload, str) else json.dumps(payload))


def port_open(port: int, host: str = "127.0.0.1") -> bool:
    try:
        with socket.create_connection((host, port), timeout=1):
            return True
    except OSError:
        return False


# daemon.json as the command line reads it. The configured port is the fake daemon, which is open. So "stop" reports a
# manual stop when it rejects the file, and reaches nothing else when it reads it.


def _status(home: Path, daemon: FakeDaemon, **fields: Any) -> dict[str, Any]:
    _config(home, daemon.port)
    write_daemon(home, {"token": "t", "host": "127.0.0.1", "port": daemon.port, **fields})
    result = run_cli("status", env={"REFRACT_HOME": str(home)})
    assert result.code == 0, result.err
    return json.loads(result.out)


def test_status_reads_the_pid_of_a_valid_daemon_file(home: Path, daemon: FakeDaemon) -> None:
    assert _status(home, daemon, pid=123)["pid"] == 123


@pytest.mark.parametrize("fields", [{"pid": None}, {"pid": "123"}, {"pid": True}, {"pid": 1.5}, {}])
def test_status_reads_an_invalid_or_missing_pid_as_none(home: Path, daemon: FakeDaemon, fields) -> None:
    assert _status(home, daemon, **fields)["pid"] is None


@pytest.mark.parametrize("port", [1, 65535])
def test_stop_reads_a_daemon_file_with_a_port_at_the_limits(home: Path, daemon: FakeDaemon, port: int) -> None:
    _config(home, daemon.port)
    write_daemon(home, {"token": "t", "host": "127.0.0.1", "port": port, "pid": 123})
    result = _stop(home)
    assert (result.code, result.out) == (0, "Refract daemon is not running.\n")
    assert daemon.requests == []


@pytest.mark.parametrize(
    "payload",
    [
        "{not json",
        [],
        "null",
        {"host": "127.0.0.1", "port": "PORT"},
        {"token": "", "host": "127.0.0.1", "port": "PORT"},
        {"token": "t", "port": "PORT"},
        {"token": "t", "host": "127.0.0.1"},
        {"token": "t", "host": "127.0.0.1", "port": True},
        {"token": "t", "host": "127.0.0.1", "port": 0},
        {"token": "t", "host": "127.0.0.1", "port": 65536},
        {"token": "t", "host": "127.0.0.1", "port": "80"},
    ],
)
def test_stop_rejects_an_invalid_daemon_file(home: Path, daemon: FakeDaemon, payload: Any) -> None:
    _config(home, daemon.port)
    if isinstance(payload, dict) and payload.get("port") == "PORT":
        payload = {**payload, "port": daemon.port}
    write_daemon(home, payload)
    result = _stop(home)
    assert (result.code, result.out) == (1, "Cannot stop the Refract daemon automatically. Stop it manually.\n")
    assert daemon.requests == []


def test_a_job_command_reads_the_endpoint_without_the_daemon_token(home: Path, daemon: FakeDaemon) -> None:
    env = bb_host_job(home, daemon.port)
    write_daemon(home, {"host": "127.0.0.1", "port": daemon.port})
    daemon.reply = lambda _request: (200, {"post": {"id": 9}})
    result = run_cli("board", "post", "--kind", "note", "--job", "host-job", env=env, stdin=b"done\n")
    assert (result.code, result.out) == (0, "post 9\n"), result.err
    assert daemon.requests[0].json()["token"] == HOST_TOKEN


@pytest.mark.parametrize(
    "payload",
    [
        "{not json",
        [],
        "null",
        {"port": "PORT"},
        {"host": "", "port": "PORT"},
        {"host": "127.0.0.1"},
        {"host": "127.0.0.1", "port": True},
        {"host": "127.0.0.1", "port": 0},
        {"host": "127.0.0.1", "port": 65536},
        {"host": "127.0.0.1", "port": "8765"},
    ],
)
def test_a_job_command_rejects_an_invalid_endpoint(home: Path, daemon: FakeDaemon, payload: Any) -> None:
    env = bb_host_job(home, daemon.port)
    if isinstance(payload, dict) and payload.get("port") == "PORT":
        payload = {**payload, "port": daemon.port}
    write_daemon(home, payload)
    result = run_cli("board", "prompt", "--job", "host-job", env=env)
    assert (result.code, result.err) == (1, "The Refract daemon endpoint is unavailable.\n")
    assert daemon.requests == []


@pytest.mark.parametrize("host", ["0.0.0.0", "127.0.0.1"])
def test_status_and_stop_connect_to_loopback_for_a_wildcard_bind_host(home: Path, daemon: FakeDaemon, host: str) -> None:
    _config(home, daemon.port, host=host)
    status = run_cli("status", env={"REFRACT_HOME": str(home)})
    assert status.code == 0, status.err
    assert json.loads(status.out)["url"] == f"http://127.0.0.1:{daemon.port}"
    assert [request.path for request in daemon.requests] == ["/mcp"]
    result = _stop(home)
    assert (result.code, result.out) == (1, "Cannot stop the Refract daemon automatically. Stop it manually.\n")


def test_stop_reads_an_ipv6_host_from_the_config(home: Path) -> None:
    try:
        listener = socket.socket(socket.AF_INET6)
        listener.bind(("::1", 0))
    except OSError:
        pytest.skip("this machine has no IPv6 loopback")
    with listener:
        listener.listen()
        _config(home, listener.getsockname()[1], host="::1")
        result = _stop(home)
    assert (result.code, result.out) == (1, "Cannot stop the Refract daemon automatically. Stop it manually.\n")


# Black-box cases through the command line under test


def _config(home: Path, port: int, *, host: str = "127.0.0.1") -> None:
    (home / "config.toml").write_text(
        f'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\nhost = "{host}"\nport = {port}\n\n'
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
        (404, {}, 1, "Failed: the daemon rejected shutdown (HTTP 404)."),
        (503, {}, 1, "Failed: the daemon rejected shutdown (HTTP 503)."),
        (200, b"nope", 1, "Failed: the daemon sent an unreadable shutdown reply."),
        (200, {"stopping": True, "running": "2", "queued": 0}, 1, "Failed: the daemon sent an unreadable shutdown reply."),
    ],
    ids=["busy", "http-401", "http-404", "http-503", "unreadable", "bad-count"],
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


def test_stop_force_reports_a_daemon_that_refuses(home: Path, daemon: FakeDaemon) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})
    daemon.reply = lambda _request: (200, {"stopping": False, "running": 2, "queued": 3})
    result = _stop(home, "--force")
    assert (result.code, result.out) == (1, "Refused: 2 running, 3 queued job(s).\n")
    assert daemon.requests[0].body == b'{"force": true}'


def test_stop_reports_a_shutdown_request_that_times_out(home: Path, daemon: FakeDaemon) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})
    release = threading.Event()

    def reply(_request):
        release.wait(30)
        return 200, {}

    daemon.reply = reply
    try:
        result = _stop(home)
    finally:
        release.set()
    assert (result.code, result.out) == (1, "Failed: the shutdown request timed out.\n")


def test_stop_reports_a_daemon_that_drops_the_connection(home: Path) -> None:
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": listener.getsockname()[1]})

        def drop() -> None:
            connection, _address = listener.accept()
            connection.recv(65536)
            connection.close()

        threading.Thread(target=drop, daemon=True).start()
        result = _stop(home)
    assert (result.code, result.out) == (1, "Failed: cannot reach the daemon.\n")


@pytest.mark.parametrize("gone", ["neither", "file", "port"])
def test_stop_fails_while_the_daemon_has_not_left(home: Path, daemon: FakeDaemon, gone: str) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})

    def reply(_request):
        if gone == "file":
            (home / "daemon.json").unlink()
        elif gone == "port":
            threading.Timer(0.3, daemon.close).start()
        return 200, {"stopping": True, "running": 0, "queued": 0}

    daemon.reply = reply
    started = time.monotonic()
    result = _stop(home)
    assert (result.code, result.out) == (1, "Failed: the daemon may still be stopping.\n")
    assert time.monotonic() - started >= 10


def test_a_forced_stop_waits_longer_than_a_plain_stop(home: Path, daemon: FakeDaemon) -> None:
    write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": daemon.port})

    def leave() -> None:
        (home / "daemon.json").unlink()
        daemon.close()

    def reply(_request):
        # Later than the 10 s wait of a plain stop, and within the 30 s wait of a forced stop.
        threading.Timer(13, leave).start()
        return 200, {"stopping": True, "running": 1, "queued": 2}

    daemon.reply = reply
    result = _stop(home, "--force")
    assert (result.code, result.out) == (0, "Stopped the Refract daemon. Forced stop: 1 running, 2 queued job(s).\n")


# restart. A fake "refract" comes first on PATH, so a restart starts it and never an installed one. HOME and
# XDG_CONFIG_HOME name an empty directory, so it finds no installed login service. On Windows a restart starts no service.

_FAKE_SERVE = """
import os, sys, time
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from socketserver import TCPServer

home = Path(os.environ["REFRACT_HOME"])
with (home / "spawned").open("a") as out:
    out.write(" ".join(sys.argv[1:]) + "\\n")


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


if os.environ["FAKE_PORT"]:
    # HTTPServer looks up the host name when it binds, which can take longer than the start timeout on macOS.
    TCPServer.allow_reuse_address = True
    server = TCPServer(("127.0.0.1", int(os.environ["FAKE_PORT"])), Handler)
    server.timeout = 0.1
    deadline = time.monotonic() + 30
    while not (home / "quit").exists() and time.monotonic() < deadline:
        server.handle_request()
"""


def _restart_env(home: Path, bin_dir: Path) -> dict[str, str]:
    system = ["/usr/bin", "/bin"]
    if sys.platform == "win32":
        # A ".cmd" launcher runs through PowerShell.
        system32 = Path(os.environ["SYSTEMROOT"]) / "System32"
        system = [str(system32), str(system32 / "WindowsPowerShell" / "v1.0")]
    user = home / "user"
    user.mkdir(exist_ok=True)
    return {
        "REFRACT_HOME": str(home),
        "HOME": str(user),
        "XDG_CONFIG_HOME": str(user / ".config"),
        "PATH": os.pathsep.join([str(bin_dir), *system]),
    }


@pytest.mark.parametrize(
    ("case", "force", "code", "message"),
    [
        ("start", False, 0, "Started the Refract daemon."),
        ("start-timeout", False, 1, "Failed: the Refract daemon did not start in time."),
        ("after-stop", False, 0, "Started the Refract daemon."),
        ("forced", True, 0, "Started the Refract daemon."),
        ("stale", False, 0, "Started the Refract daemon."),
        ("refused", False, 1, "Refused: 2 running, 3 queued job(s)."),
        ("stop-failed", False, 1, "Failed: the daemon rejected shutdown (HTTP 503)."),
    ],
)
def test_restart_stops_the_daemon_and_starts_refract_serve(
    home: Path, daemon: FakeDaemon, case: str, force: bool, code: int, message: str
) -> None:
    bin_dir = home / "bin"
    bin_dir.mkdir()
    script = home / "fake_serve.py"
    script.write_text(_FAKE_SERVE, encoding="utf-8")
    install_launcher(bin_dir, "refract", script)
    port = _free_port()
    _config(home, port)
    env = {**_restart_env(home, bin_dir), "FAKE_PORT": "" if case == "start-timeout" else str(port)}
    running = case not in {"start", "start-timeout"}
    if running:
        old_port = _free_port() if case == "stale" else daemon.port
        write_daemon(home, {"token": "tok", "host": "127.0.0.1", "port": old_port, "pid": 123})

    def leave() -> None:
        (home / "daemon.json").unlink()
        daemon.close()

    def reply(_request):
        if case == "stop-failed":
            return 503, {}
        if case == "refused":
            return 200, {"stopping": False, "running": 2, "queued": 3}
        threading.Timer(0.3, leave).start()
        return 200, {"stopping": True, "running": 0, "queued": 0}

    daemon.reply = reply
    spawned = home / "spawned"
    try:
        started = time.monotonic()
        result = run_cli("restart", *(["--force"] if force else []), env=env)
        assert (result.code, result.out.strip().splitlines()[-1]) == (code, message), result.err
        sent = [(request.path, request.headers["authorization"], request.body) for request in daemon.requests]
        body = b'{"force": true}' if force else b""
        posted = running and case != "stale"
        assert sent == ([("/dashboard/api/shutdown", "Bearer tok", body)] if posted else [])
        if case in {"refused", "stop-failed"}:
            time.sleep(2)
            assert not spawned.exists()
        else:
            assert _until(lambda: spawned.exists() and spawned.read_text().endswith("\n"))
            assert spawned.read_text() == "serve\n"
        if case == "start-timeout":
            assert time.monotonic() - started >= 10
    finally:
        (home / "quit").touch()


def test_restart_leaves_a_detached_daemon_that_stop_ends(home: Path) -> None:
    bin_dir = home / "bin"
    bin_dir.mkdir()
    _install_refract_launcher(bin_dir, refract_command()[0])
    install_launcher(bin_dir, "codex", home / "no-such-script.py")
    port = _free_port()
    _config(home, port)
    env = _restart_env(home, bin_dir)
    pid: int | None = None
    try:
        result = run_cli("restart", env=env)
        assert (result.code, result.out) == (0, "Started the Refract daemon.\n"), result.err
        pid = int(json.loads((home / "daemon.json").read_text())["pid"])
        assert _running(pid) and port_open(port)
        if sys.platform != "win32":
            assert os.getpgid(pid) != os.getpgrp()
        result = run_cli("stop", env=env)
        assert (result.code, result.out) == (0, "Stopped the Refract daemon.\n"), result.err
        assert _until(lambda: not _running(pid))
    finally:
        if pid is not None and _running(pid):
            os.kill(pid, signal.SIGTERM)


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
            return daemon_file.exists() and port_open(contract.port)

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
        assert not port_open(contract.port)


def test_a_second_serve_on_the_home_of_a_running_daemon_exits_with_a_bind_error(tmp_path: Path) -> None:
    contract = ContractDaemon(tmp_path)
    contract.start()
    try:
        result = run_cli("serve", "--log-file", "-", env=contract.env())
        assert result.code == 1
        assert f"error while attempting to bind on address ('127.0.0.1', {contract.port})" in result.err
    finally:
        contract.stop()
