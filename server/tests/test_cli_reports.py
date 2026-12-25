"""Snapshots of refract doctor and refract status, through the command line under test."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.launchers import install_launcher
from tests.test_board_cli import FakeDaemon, Result, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")

CONFIG = """\
schema_version = 4

[daemon]
default_profile = "balanced"
port = 9911

[[targets]]
id = "primary"
backend = "codex"

[[targets]]
id = "other"
backend = "claude"

[profiles.balanced]
worker = "primary"
"""

DOCTOR = """\
{
  "home": HOME,
  "home_writable": true,
  "logging": {
    "level": "INFO",
    "file": LOG
  },
  "targets": {
    "primary": {
      "backend": "codex",
      "executable": PRIMARY
    },
    "other": {
      "backend": "claude",
      "executable": OTHER
    }
  },
  "profile_issues": []
}
"""


@pytest.fixture
def home(tmp_path: Path) -> Path:
    path = tmp_path / "refract"
    path.mkdir()
    (path / "config.toml").write_text(CONFIG, encoding="utf-8")
    return path


def _write_config(home: Path, port: int, host: str | None = None) -> None:
    lines = f"port = {port}" + (f'\nhost = "{host}"\nremote_access = true' if host else "")
    (home / "config.toml").write_text(CONFIG.replace("port = 9911", lines), encoding="utf-8")


def _run(home: Path, *argv: str, **env: str) -> Result:
    return run_cli(*argv, env={"REFRACT_HOME": str(home), **env})


@pytest.mark.parametrize(("found", "code"), [(True, 0), (False, 1)], ids=["all-found", "none-found"])
def test_doctor_output_matches_the_snapshot(home: Path, tmp_path: Path, found: bool, code: int) -> None:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    if found:
        for name in ("codex", "claude"):
            install_launcher(bin_dir, name, tmp_path / "unused.py")
    result = _run(home, "doctor", PATH=str(bin_dir))
    assert result.code == code, result.err
    targets = json.loads(result.out)["targets"]
    executables = [targets[name]["executable"] for name in ("primary", "other")]
    assert [bool(value) for value in executables] == [found, found]
    expected = DOCTOR.replace("HOME", json.dumps(home.as_posix())).replace("LOG", json.dumps(f"{home.as_posix()}/refract.log"))
    expected = expected.replace("PRIMARY", json.dumps(executables[0])).replace("OTHER", json.dumps(executables[1]))
    assert result.out == expected


def test_status_output_matches_the_snapshot(home: Path) -> None:
    _write_config(home, 1)
    result = _run(home, "status")
    assert (result.code, result.out) == (1, '{"running": false, "url": "http://127.0.0.1:1", "pid": null}\n')


@pytest.mark.parametrize("status", [200, 406])
@pytest.mark.parametrize(
    ("payload", "pid"),
    [
        ({"token": "t", "host": "127.0.0.1", "pid": 42}, "42"),
        (None, "null"),
        ({"token": "t", "host": "127.0.0.2", "pid": 42}, "null"),
        ({"token": "t", "host": "127.0.0.1", "pid": True}, "null"),
        ({"token": "t", "host": "127.0.0.1", "pid": "42"}, "null"),
    ],
    ids=["matching", "missing-file", "different-endpoint", "bool-pid", "string-pid"],
)
def test_status_reports_pid_only_for_matching_running_daemon(
    home: Path, daemon: FakeDaemon, status: int, payload: dict | None, pid: str,
) -> None:
    _write_config(home, daemon.port, "0.0.0.0")
    daemon.reply = lambda _request: (status, {})
    if payload is not None:
        (home / "daemon.json").write_text(json.dumps({**payload, "port": daemon.port}), encoding="utf-8")
    result = _run(home, "status")
    assert (result.code, result.out) == (0, f'{{"running": true, "url": "{daemon.url}", "pid": {pid}}}\n')
    assert [request.path for request in daemon.requests] == ["/mcp"]


def test_stats_connects_to_loopback_for_wildcard_bind_host(home: Path, daemon: FakeDaemon) -> None:
    _write_config(home, daemon.port, "0.0.0.0")
    daemon.reply = lambda _request: (200, b"{}")
    result = _run(home, "stats", "--json")
    assert (result.code, result.out) == (0, "{}")
    assert daemon.requests[0].path.startswith("/dashboard/api/stats?days=7&tz_offset_minutes=")
    _write_config(home, 1, "0.0.0.0")
    result = _run(home, "stats")
    assert (result.code, result.err) == (1, "Refract daemon is not running.\n")
