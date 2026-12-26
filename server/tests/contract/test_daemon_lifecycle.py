"""Contract tests for daemon.json and for the exit codes of the daemon process."""

from __future__ import annotations

import json
import os
import socket
import stat
import subprocess
from collections.abc import Iterator
from pathlib import Path

import pytest

from tests.contract.conftest import SERVER_DIR, ContractDaemon
from tests.harness import process_group_kwargs, refract_command

_BASE_KEYS = {"token", "host", "port", "version", "pid", "ask_token"}


@pytest.fixture
def daemon(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[ContractDaemon]:
    """A daemon that is not started, so that a test can change its config first."""
    # On Windows a daemon that inherits this variable serves from a child process, which has another process ID.
    monkeypatch.delenv("REFRACT_TOKEN", raising=False)
    instance = ContractDaemon(tmp_path)
    try:
        yield instance
    finally:
        instance.stop()


def _rewrite_config(daemon: ContractDaemon, old: str, new: str) -> None:
    text = daemon.config_path.read_text(encoding="utf-8")
    assert old in text
    daemon.config_path.write_text(text.replace(old, new), encoding="utf-8")


def _enable_mcp_auth(daemon: ContractDaemon) -> None:
    _rewrite_config(daemon, "ask_timeout_s = 15", "ask_timeout_s = 15\nmcp_auth = true")


def _stop_through_the_api(daemon: ContractDaemon, token: str) -> None:
    """Ask the idle daemon to stop, and require that its process exits by itself with code 0."""
    process = daemon.process
    assert process is not None
    response = daemon.http_request("POST", "/dashboard/api/shutdown", headers={"Authorization": f"Bearer {token}"})
    assert response.status == 200, response.body
    assert process.wait(timeout=30) == 0


def _serve_to_exit(daemon: ContractDaemon) -> subprocess.CompletedProcess[str]:
    """Run a daemon that must fail at startup."""
    return subprocess.run(
        [*refract_command(), "serve", "--host", "127.0.0.1", "--port", str(daemon.port), "--log-file", "-"],
        cwd=SERVER_DIR,
        env=daemon.env(),
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
        **process_group_kwargs(),
    )


def test_daemon_json_is_private_complete_and_removed_after_an_idle_shutdown(daemon: ContractDaemon) -> None:
    _rewrite_config(daemon, 'level = "WARNING"', 'level = "DEBUG"')
    daemon.start()
    path = daemon.home / "daemon.json"
    if os.name != "nt":  # File modes are POSIX-only.
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
    data = json.loads(path.read_text(encoding="utf-8"))
    assert set(data) == _BASE_KEYS
    assert data["pid"] == daemon.process.pid
    assert (data["host"], data["port"]) == ("127.0.0.1", daemon.port)
    assert data["version"]
    assert len(data["token"]) == 64
    int(data["token"], 16)
    assert not (daemon.home / "mcp_token").exists()

    _stop_through_the_api(daemon, data["token"])

    assert not path.exists()
    assert not list(daemon.home.glob(".daemon*"))
    log = daemon.log_file.read_text(encoding="utf-8", errors="replace")
    assert data["token"] not in log
    assert data["ask_token"] not in log


def test_daemon_json_holds_the_mcp_token_when_mcp_auth_is_on(daemon: ContractDaemon) -> None:
    _enable_mcp_auth(daemon)
    _rewrite_config(daemon, 'level = "WARNING"', 'level = "DEBUG"')
    daemon.start()
    path = daemon.home / "daemon.json"
    token_path = daemon.home / "mcp_token"
    data = json.loads(path.read_text(encoding="utf-8"))
    assert set(data) == _BASE_KEYS | {"mcp_token"}
    assert data["mcp_token"] == token_path.read_text(encoding="utf-8").strip()
    assert data["token"] != data["mcp_token"]

    _stop_through_the_api(daemon, data["token"])

    assert not path.exists()
    assert token_path.is_file()
    assert data["mcp_token"] not in daemon.log_file.read_text(encoding="utf-8", errors="replace")


def test_serve_exits_with_the_startup_failure_code_when_startup_fails(daemon: ContractDaemon) -> None:
    _enable_mcp_auth(daemon)
    (daemon.home / "mcp_token").mkdir()  # The token file cannot be read or written.

    completed = _serve_to_exit(daemon)

    assert completed.returncode == 3, completed.stdout + completed.stderr
    assert not (daemon.home / "daemon.json").exists()


def test_serve_exits_with_code_one_when_the_port_is_taken(daemon: ContractDaemon) -> None:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as holder:
        holder.bind(("127.0.0.1", daemon.port))
        holder.listen()

        completed = _serve_to_exit(daemon)

    assert completed.returncode == 1, completed.stdout + completed.stderr
    assert not (daemon.home / "daemon.json").exists()
