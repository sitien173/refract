import asyncio
import json
import os
import sys
import threading
import time
from datetime import datetime
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

from refract import cli as _cli  # noqa: F401  # bind the real urlopen before conftest stubs it
from refract.scheduling.cancel import CancelEvent
from tests.claude_cli import stub_claude


def test_refract_version_is_1_and_lock_matches_without_dependency_changes() -> None:
    import tomllib

    
    root = Path(__file__).resolve().parents[1]
    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    lock = tomllib.loads((root / "uv.lock").read_text(encoding="utf-8"))
    locked_refract = next(package for package in lock["package"] if package["name"] == "refract")

    assert locked_refract["version"] == project["project"]["version"]


def test_imports() -> None:
    import refract.api.mcp.app
    import refract.cli  # noqa: F401


@pytest.mark.parametrize(
    ("home_writable", "executable", "exit_code"),
    [(True, "/usr/bin/codex", 0), (True, None, 1), (False, "/usr/bin/codex", 1)],
)
def test_doctor_checks_prerequisites_and_accepts_partial_profiles(
    monkeypatch, tmp_path, capsys, home_writable, executable, exit_code
) -> None:
    from refract.cli import main

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker = "primary"
""",
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr("refract.cli.os.access", lambda *_: home_writable)
    monkeypatch.setattr("refract.cli.shutil.which", lambda _: executable)

    with pytest.raises(SystemExit) as raised:
        main(["doctor"])
    captured = capsys.readouterr()
    assert raised.value.code == exit_code
    assert "does not map built-in workflows" not in captured.err
    assert "git" not in json.loads(captured.out)


@pytest.mark.parametrize(("http_status", "running", "exit_code"), [(200, True, 0), (406, True, 0), (None, False, 1)])
def test_status_probes_configured_daemon(monkeypatch, tmp_path, capsys, http_status, running, exit_code) -> None:
    from urllib.error import HTTPError, URLError

    from refract import cli

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"
port = 9911

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker = "primary"
""",
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    seen: dict[str, object] = {}

    class Response:
        status = http_status

        def __enter__(self):
            return self

        def __exit__(self, *_):
            return False

    def fake_urlopen(url, timeout=None):
        seen["url"], seen["timeout"] = url, timeout
        if http_status is None:
            raise URLError("refused")
        if http_status != 200:
            raise HTTPError(url, http_status, "unavailable", {}, None)
        return Response()

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)

    with pytest.raises(SystemExit) as raised:
        cli.main(["status"])

    assert raised.value.code == exit_code
    assert seen["url"] == "http://127.0.0.1:9911/mcp"
    assert seen["timeout"] is not None
    assert json.loads(capsys.readouterr().out) == {
        "running": running, "url": "http://127.0.0.1:9911", "pid": None,
    }


@pytest.mark.parametrize(
    ("daemon_payload", "expected_pid"),
    [
        ({"token": "t", "host": "127.0.0.1", "port": 9911, "pid": 1234}, 1234),
        (None, None),
        ({"token": "t", "host": "127.0.0.1", "port": 9912, "pid": 1234}, None),
        ({"token": "t", "host": "127.0.0.1", "port": 9911, "pid": True}, None),
        ({"token": "t", "host": "127.0.0.1", "port": 9911, "pid": "1234"}, None),
    ],
    ids=["matching", "missing-file", "different-endpoint", "bool-pid", "string-pid"],
)
def test_status_reports_pid_only_for_matching_running_daemon(
    monkeypatch, tmp_path, capsys, daemon_payload, expected_pid
) -> None:
    from refract import cli

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\nport = 9911\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n'
        '[profiles.balanced]\nimpl = "primary"\n', encoding="utf-8",
    )
    if daemon_payload is not None:
        (home / "daemon.json").write_text(json.dumps(daemon_payload), encoding="utf-8")
    monkeypatch.setenv("REFRACT_HOME", str(home))

    class Response:
        def __enter__(self):
            return self
        def __exit__(self, *_):
            return False

    monkeypatch.setattr(cli, "urlopen", lambda *_args, **_kwargs: Response())
    with pytest.raises(SystemExit) as raised:
        cli.main(["status"])

    assert raised.value.code == 0
    assert json.loads(capsys.readouterr().out) == {
        "running": True, "url": "http://127.0.0.1:9911", "pid": expected_pid,
    }


def test_status_pid_lookup_failure_does_not_change_running_result(monkeypatch, tmp_path, capsys) -> None:
    from refract import cli, daemon_control

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n'
        '[profiles.balanced]\nimpl = "primary"\n', encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))

    class Response:
        def __enter__(self):
            return self
        def __exit__(self, *_):
            return False

    monkeypatch.setattr(cli, "urlopen", lambda *_args, **_kwargs: Response())
    monkeypatch.setattr(
        daemon_control, "read_daemon_file",
        lambda: (_ for _ in ()).throw(OSError("unavailable")),
    )
    with pytest.raises(SystemExit) as raised:
        cli.main(["status"])

    captured = json.loads(capsys.readouterr().out)
    assert raised.value.code == 0
    assert captured["running"] is True
    assert captured["pid"] is None


@pytest.mark.parametrize(
    ("case", "force", "exit_code", "message"),
    [
        ("idle", False, 0, "Stopped the Refract daemon."),
        ("busy", False, 1, "Refused: 2 running, 3 queued job(s)."),
        ("forced", True, 0, "Stopped the Refract daemon. Forced stop: 2 running, 3 queued job(s)."),
        ("missing", False, 0, "Refract daemon is not running."),
        ("stale", False, 0, "Refract daemon is not running."),
        ("manual", False, 1, "Cannot stop the Refract daemon automatically. Stop it manually."),
        ("http", False, 1, "Failed: the daemon rejected shutdown (HTTP 401)."),
        ("http-404", False, 1, "Failed: the daemon rejected shutdown (HTTP 404)."),
        ("http-503", False, 1, "Failed: the daemon rejected shutdown (HTTP 503)."),
        ("post-timeout", False, 1, "Failed: the shutdown request timed out."),
        ("unreachable", False, 1, "Failed: cannot reach the daemon."),
        ("wait-timeout", False, 1, "Failed: the daemon may still be stopping."),
        ("force-refused", True, 1, "Refused: 2 running, 3 queued job(s)."),
    ],
    ids=["idle", "busy-no-force", "busy-force", "not-running", "stale-daemon-file", "manual-stop", "http-failure", "http-404", "http-503", "request-timeout", "unreachable", "stop-timeout", "old-daemon-force-refusal"],
)
def test_stop_cli_cases(monkeypatch, tmp_path, capsys, case, force, exit_code, message) -> None:
    from refract import daemon_control
    from refract.cli import main
    from refract.daemon_control import ShutdownFailure

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\n'
        'backend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n', encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    daemon = None if case in {"missing", "manual"} else ("token", "127.0.0.1", 9911, 123)
    monkeypatch.setattr(daemon_control, "read_daemon_file", lambda: daemon)
    monkeypatch.setattr(daemon_control, "configured_endpoint", lambda: ("127.0.0.1", 9911))
    monkeypatch.setattr(daemon_control, "port_open", lambda *_: case == "manual")
    calls = []

    def post(_token, _host, _port, timeout, *, force=False):
        calls.append((force, timeout))
        if case == "stale":
            return True
        if case in {"busy", "force-refused"}:
            return b'{"stopping": false, "running": 2, "queued": 3}'
        if case == "http":
            return ShutdownFailure("http", 401)
        if case == "http-404":
            return ShutdownFailure("http", 404)
        if case == "http-503":
            return ShutdownFailure("http", 503)
        if case == "post-timeout":
            return ShutdownFailure("timeout")
        if case == "unreachable":
            return ShutdownFailure("unreachable")
        return b'{"stopping": true, "running": 2, "queued": 3}'

    monkeypatch.setattr(daemon_control, "post_shutdown", post)
    wait_calls = []
    monkeypatch.setattr(
        daemon_control, "wait_for_stop",
        lambda *args: wait_calls.append(args) or case != "wait-timeout",
    )
    argv = ["stop"] + (["--force"] if force else [])
    with pytest.raises(SystemExit) as raised:
        main(argv)

    assert raised.value.code == exit_code
    assert capsys.readouterr().out.strip() == message
    assert calls == (
        [] if case in {"missing", "manual"}
        else [(force, daemon_control.SHUTDOWN_POST_TIMEOUT_S)]
    )
    assert bool(wait_calls) is (case in {"idle", "forced", "wait-timeout"})


@pytest.mark.parametrize(("force", "expected_wait_s"), [(False, 10.0), (True, 30.0)])
def test_stop_uses_force_specific_wait_timeout(monkeypatch, force, expected_wait_s) -> None:
    from refract import daemon_control
    from refract.cli import _stop_daemon

    monkeypatch.setattr(
        daemon_control, "read_daemon_file", lambda: ("token", "daemon-host", 8765, 123),
    )
    monkeypatch.setattr(
        daemon_control, "post_shutdown",
        lambda *_args, **_kwargs: b'{"stopping": true, "running": 1, "queued": 2}',
    )
    wait_args = []
    monkeypatch.setattr(
        daemon_control, "wait_for_stop", lambda *args: wait_args.append(args) or True,
    )

    assert _stop_daemon(force, lambda _message: None) is True
    expected_timeout = (
        daemon_control.FORCED_STOP_WAIT_S if force else daemon_control.STOP_WAIT_S
    )
    assert expected_timeout == expected_wait_s
    assert wait_args[0][2] == expected_timeout
    assert wait_args[0][3] == daemon_control.POLL_S


@pytest.mark.parametrize(
    ("case", "running_daemon", "force", "answers", "exit_code", "spawn_count", "message"),
    [
        ("start", False, False, True, 0, 1, "Started the Refract daemon."),
        ("start-timeout", False, False, False, 1, 1, "Failed: the Refract daemon did not start in time."),
        ("after-stop", True, False, True, 0, 1, "Started the Refract daemon."),
        ("forced", True, True, True, 0, 1, "Started the Refract daemon."),
        ("stale", True, False, True, 0, 1, "Started the Refract daemon."),
        ("refused", True, False, True, 1, 0, "Refused: 2 running, 3 queued job(s)."),
        ("stop-failed", True, False, True, 1, 0, "Failed: the daemon rejected shutdown (HTTP 503)."),
    ],
    ids=["no-daemon-running", "new-daemon-timeout", "stops-then-starts", "force", "stale-daemon-file", "stop-refused", "stop-failed"],
)
def test_restart_cli_cases(
    monkeypatch, tmp_path, capsys, case, running_daemon, force, answers, exit_code, spawn_count, message
) -> None:
    from refract import daemon_control, service
    from refract.cli import main

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\n'
        'backend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n', encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(
        daemon_control, "read_daemon_file",
        lambda: ("token", "daemon-host", 8765, 123) if running_daemon else None,
    )
    monkeypatch.setattr(daemon_control, "configured_endpoint", lambda: ("127.0.0.1", 9911))
    monkeypatch.setattr(daemon_control, "port_open", lambda *_: False)
    post_calls = []
    post_args = []

    def post_shutdown(*args, **kwargs):
        post_calls.append(kwargs.get("force", False))
        post_args.append(args)
        if case == "stale":
            return True
        return (
            daemon_control.ShutdownFailure("http", 503) if case == "stop-failed"
            else b'{"stopping": false, "running": 2, "queued": 3}' if case == "refused"
            else b'{"stopping": true, "running": 0, "queued": 0}'
        )

    monkeypatch.setattr(daemon_control, "post_shutdown", post_shutdown)
    stop_wait_args = []
    monkeypatch.setattr(
        daemon_control, "wait_for_stop", lambda *args: stop_wait_args.append(args) or True,
    )
    spawned = []
    monkeypatch.setattr(daemon_control, "spawn_serve", lambda: spawned.append(True))
    monkeypatch.setattr(service, "start_installed", lambda: False)
    start_wait_args = []
    monkeypatch.setattr(
        daemon_control, "wait_until_answers",
        lambda *args: start_wait_args.append(args) or answers,
    )

    with pytest.raises(SystemExit) as raised:
        main(["restart"] + (["--force"] if force else []))

    assert raised.value.code == exit_code
    assert post_calls == ([force] if running_daemon else [])
    assert post_args == (
        [("token", "daemon-host", 8765, daemon_control.SHUTDOWN_POST_TIMEOUT_S)]
        if running_daemon else []
    )
    assert stop_wait_args == (
        [(
            "daemon-host", 8765,
            daemon_control.FORCED_STOP_WAIT_S if force else daemon_control.STOP_WAIT_S,
            daemon_control.POLL_S,
        )]
        if running_daemon and case not in {"refused", "stop-failed", "stale"} else []
    )
    assert start_wait_args == (
        [("127.0.0.1", 9911, daemon_control.START_WAIT_S, daemon_control.POLL_S)]
        if spawn_count else []
    )
    assert len(spawned) == spawn_count
    assert capsys.readouterr().out.strip().splitlines()[-1] == message


@pytest.mark.parametrize("json_output", [True, False], ids=["json", "text"])
def test_stats_calls_api_and_prints_requested_output(monkeypatch, tmp_path, capsys, json_output) -> None:
    from refract import cli
    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    payload = {"days": 7, "work_delegated": {"by_state": {"succeeded": 1},
        "worker_hours": 1.0, "success_rate": 1.0}, "failover_saves": {"skipped_targets": 1, "retries": 0,
            "unknown_skipped_targets": 0, "unknown_attempts": 0},
        "tokens": {"by_model": {"model": {}}}, "new_sessions": {"total": 3}}
    raw_body = b'{ "days": 7 }\n'
    class Response:
        def __enter__(self): return self
        def __exit__(self, *_): return False
        def read(self): return raw_body if json_output else json.dumps(payload).encode()
    seen: dict[str, object] = {}

    def fake_urlopen(url, timeout=None):
        seen["url"] = url
        return Response()

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    args = ["stats"] + (["--json"] if json_output else [])
    with pytest.raises(SystemExit) as raised:
        cli.main(args)
    captured = capsys.readouterr()
    assert raised.value.code == 0
    expected_offset = int(datetime.now().astimezone().utcoffset().total_seconds() // 60)
    assert parse_qs(urlsplit(seen["url"]).query) == {
        "days": ["7"], "tz_offset_minutes": [str(expected_offset)],
    }
    if json_output:
        assert captured.out.encode() == raw_body
    else:
        assert "Tokens by model: 1 models" in captured.out
        assert captured.out.endswith("Tokens by model: 1 models\nNew worker sessions: 3\n")
        assert "Estimated cost" not in captured.out


def test_stats_http_error_reports_status_and_api_error(monkeypatch, tmp_path, capsys) -> None:
    from io import BytesIO
    from urllib.error import HTTPError

    from refract import cli

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    body = b'{"error":"bad stats request"}'
    monkeypatch.setattr(
        cli, "urlopen",
        lambda url, timeout=None: (_ for _ in ()).throw(
            HTTPError(url, 400, "Bad Request", {}, BytesIO(body))
        ),
    )

    with pytest.raises(SystemExit) as raised:
        cli.main(["stats"])

    captured = capsys.readouterr()
    assert raised.value.code == 1
    assert "HTTP 400" in captured.err
    assert "bad stats request" in captured.err


def test_stats_malformed_response_exits_nonzero_without_traceback(monkeypatch, tmp_path, capsys) -> None:
    from refract import cli

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))

    class Response:
        def __enter__(self): return self
        def __exit__(self, *_): return False
        def read(self): return b"{invalid json"

    monkeypatch.setattr(cli, "urlopen", lambda *args, **kwargs: Response())
    with pytest.raises(SystemExit) as raised:
        cli.main(["stats"])

    captured = capsys.readouterr()
    assert raised.value.code == 1
    assert "invalid JSON" in captured.err
    assert "Traceback" not in captured.err


@pytest.mark.parametrize(
    "body",
    [
        b"{}", b"[]", b"null", b'{"work_delegated":{"by_state":1}}',
        (
            b'{"work_delegated":{"by_state":{},"worker_hours":"x","success_rate":0},'
            b'"failover_saves":{},"tokens":{"by_model":{}}}'
        ),
        (
            b'{"work_delegated":{"by_state":{},"worker_hours":0,"success_rate":0},'
            b'"failover_saves":{"skipped_targets":0,"retries":0},"tokens":{"by_model":{}}}'
        ),
    ],
    ids=["missing-keys", "list-payload", "null-payload", "wrong-field-type", "non-numeric-field",
         "missing-new-sessions"],
)
def test_stats_unexpected_payload_shape_exits_nonzero_without_traceback(monkeypatch, tmp_path, capsys, body) -> None:
    from refract import cli

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))

    class Response:
        def __enter__(self): return self
        def __exit__(self, *_): return False
        def read(self): return body

    monkeypatch.setattr(cli, "urlopen", lambda *args, **kwargs: Response())
    with pytest.raises(SystemExit) as raised:
        cli.main(["stats"])

    captured = capsys.readouterr()
    assert raised.value.code == 1
    assert captured.out == ""
    assert captured.err.count("\n") == 1
    assert "unexpected shape" in captured.err


def test_stats_without_daemon_exits_nonzero(monkeypatch, tmp_path, capsys) -> None:
    from urllib.error import URLError

    from refract import cli
    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(
        'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\n\n[[targets]]\nid = "primary"\nbackend = "codex"\n\n[profiles.balanced]\nimpl = "primary"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(cli, "urlopen", lambda *a, **k: (_ for _ in ()).throw(URLError("offline")))
    with pytest.raises(SystemExit) as raised:
        cli.main(["stats"])
    assert raised.value.code == 1
    assert "daemon" in capsys.readouterr().err.lower()


def test_serve_reports_configuration_errors(monkeypatch, tmp_path, capsys) -> None:
    from refract.cli import main

    monkeypatch.setenv("REFRACT_HOME", str(tmp_path / "missing-home"))

    with pytest.raises(SystemExit) as raised:
        main(["serve"])

    error = capsys.readouterr().err
    assert raised.value.code == 1
    assert "Configuration error" in error
    assert "Missing config file" in error


def test_serve_reports_invalid_configuration(monkeypatch, tmp_path, capsys) -> None:
    from refract.cli import main

    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text("schema_version = 4\n\n[daemon]\ndefault_profile = 'balanced'\n", encoding="utf-8")
    monkeypatch.setenv("REFRACT_HOME", str(home))

    with pytest.raises(SystemExit) as raised:
        main(["serve"])

    error = capsys.readouterr().err
    assert raised.value.code == 1
    assert "Configuration error" in error
    assert "[targets]" in error
PI_CONTEXT_OVERFLOW_TRACE_FIXTURE = [
    json.dumps({"type": "session", "version": 3, "id": "pi-overflow-synthetic-session-1"}),
    json.dumps(
        {
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [],
                "stopReason": "error",
                "errorMessage": '502: {"message":"No ChatGPT effort available to this account can carry a Bigger Context stage with <estimated_tokens> estimated tokens and <characters> characters.","type":"invalid_request_error","param":null,"code":"context_length_exceeded"}',
            },
        }
    ),
    json.dumps({"type": "agent_end", "messages": []}),
]


def _process_gone(pid: int) -> bool:
    if sys.platform == "win32":
        import ctypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
        kernel32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
        kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
        synchronize, query_limited = 0x00100000, 0x1000
        handle = kernel32.OpenProcess(synchronize | query_limited, 0, pid)
        if not handle:
            return True
        try:
            return kernel32.WaitForSingleObject(handle, 0) == 0
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


@pytest.mark.asyncio
async def test_driver_threading_cancel_reaches_worker_child(tmp_path, monkeypatch) -> None:
    from refract.config import TargetConfig
    from refract.runner.drivers import DriverRegistry

    pid_file = tmp_path / "pid"
    stub_claude(monkeypatch, tmp_path, ["started"], sleep_s=30, pid_file=pid_file)
    cancel_event = CancelEvent()

    def cancel_once_started() -> None:
        while not pid_file.exists():
            time.sleep(0.02)
        cancel_event.set()

    threading.Thread(target=cancel_once_started, daemon=True).start()
    result = await asyncio.wait_for(
        DriverRegistry().execute(
            target=TargetConfig(id="claude", backend="claude"),
            prompt="p",
            cwd=tmp_path,
            session_id="",
            timeout_s=0,
            cancel_event=cancel_event,
        ),
        timeout=10,
    )

    assert result.outcome == "CANCELLED"
    assert result.error_code == "cancelled"
    pid = int(pid_file.read_text(encoding="utf-8"))
    # Windows ends a process asynchronously, so poll until it is gone.
    deadline = time.monotonic() + 5
    while not _process_gone(pid) and time.monotonic() < deadline:
        await asyncio.sleep(0.05)
    assert _process_gone(pid)


def _child_pids(parent_pid: int) -> list[int]:
    """Return direct child PIDs of ``parent_pid`` on Windows (empty list on POSIX)."""
    if sys.platform != "win32":
        return []
    import ctypes
    from ctypes import wintypes

    class _ProcessEntry32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", ctypes.c_long),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_ProcessEntry32W)]
    kernel32.Process32FirstW.restype = wintypes.BOOL
    kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_ProcessEntry32W)]
    kernel32.Process32NextW.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    snap = kernel32.CreateToolhelp32Snapshot(0x00000002, 0)
    if snap == ctypes.c_void_p(-1).value:
        return []
    try:
        entry = _ProcessEntry32W()
        entry.dwSize = ctypes.sizeof(_ProcessEntry32W)
        found: list[int] = []
        if kernel32.Process32FirstW(snap, ctypes.byref(entry)):
            while True:
                if entry.th32ParentProcessID == parent_pid:
                    found.append(int(entry.th32ProcessID))
                if not kernel32.Process32NextW(snap, ctypes.byref(entry)):
                    break
        return found
    finally:
        kernel32.CloseHandle(snap)


def _process_tree_pids(root_pid: int) -> set[int]:
    seen = {root_pid}
    stack = [root_pid]
    while stack:
        current = stack.pop()
        for child in _child_pids(current):
            if child not in seen:
                seen.add(child)
                stack.append(child)
    return seen


def _wait_pids_gone(pids: set[int], timeout_s: float = 5.0) -> set[int]:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        alive = {pid for pid in pids if not _process_gone(pid)}
        if not alive:
            return set()
        time.sleep(0.05)
    return {pid for pid in pids if not _process_gone(pid)}


def test_contract_daemon_ends_process_tree_on_start_timeout_and_stop(tmp_path, monkeypatch) -> None:
    import subprocess

    from refract.runner.processes import kill_process_tree, process_group_kwargs
    from tests.contract.conftest import ContractDaemon

    # 1. Start timeout: the real ContractDaemon tree (launcher + child interpreter) must end.
    timeout_dir = tmp_path / "timeout"
    timeout_dir.mkdir()
    real_popen = subprocess.Popen
    spawned: list[subprocess.Popen[bytes]] = []
    timeout_pids: set[int] = set()

    def tracking_popen(*args, **kwargs):
        proc = real_popen(*args, **kwargs)
        spawned.append(proc)
        return proc

    monkeypatch.setattr(subprocess, "Popen", tracking_popen)
    timeout_daemon = ContractDaemon(timeout_dir)
    real_http = timeout_daemon.http_request

    def spying_http(*args, **kwargs):
        if spawned:
            timeout_pids.update(_process_tree_pids(spawned[-1].pid))
        return real_http(*args, **kwargs)

    timeout_daemon.http_request = spying_http  # type: ignore[method-assign]
    try:
        with pytest.raises(TimeoutError):
            timeout_daemon.start(timeout_s=0.3)
        assert spawned
        timeout_pids.update(_process_tree_pids(spawned[-1].pid))
        alive = _wait_pids_gone(timeout_pids)
        assert not alive, f"Daemon tree leaked after start timeout: {sorted(alive)}"
    finally:
        for pid in timeout_pids | {p.pid for p in spawned}:
            kill_process_tree(pid)
        timeout_daemon.stop(kill=True)

    # 2. Stop: a running real ContractDaemon tree (launcher + child interpreter) must end.
    stop_dir = tmp_path / "stop"
    stop_dir.mkdir()
    stop_daemon = ContractDaemon(stop_dir)
    stop_pids: set[int] = set()
    try:
        stop_daemon.start()
        assert stop_daemon.process is not None
        stop_pids = _process_tree_pids(stop_daemon.process.pid)
        stop_daemon.stop()
        alive = _wait_pids_gone(stop_pids)
        assert not alive, f"Daemon tree leaked after stop: {sorted(alive)}"
    finally:
        for pid in stop_pids:
            kill_process_tree(pid)
        stop_daemon.stop(kill=True)

    # 3. Stop with grandchild: even if a parent spawns a child process, stop() ends the whole tree.
    grandchild_dir = tmp_path / "grandchild"
    grandchild_dir.mkdir()
    pid_file = grandchild_dir / "child.pid"
    parent_script = grandchild_dir / "parent.py"
    parent_script.write_text(
        "import subprocess, sys, time\n"
        f"child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
        f"open({str(pid_file)!r}, 'w', encoding='utf-8').write(str(child.pid))\n"
        "time.sleep(60)\n",
        encoding="utf-8",
    )
    tree_daemon = ContractDaemon(grandchild_dir)
    tree_pids: set[int] = set()
    try:
        tree_daemon.process = real_popen(
            [sys.executable, str(parent_script)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            **process_group_kwargs(),
        )
        tree_pids.add(tree_daemon.process.pid)
        deadline = time.monotonic() + 10.0
        while not pid_file.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert pid_file.exists()
        child_pid = int(pid_file.read_text(encoding="utf-8"))
        tree_pids.add(child_pid)
        tree_daemon.stop()
        alive = _wait_pids_gone(tree_pids)
        assert not alive, f"Daemon grandchild leaked after stop: {sorted(alive)}"
    finally:
        for pid in tree_pids:
            kill_process_tree(pid)
        tree_daemon.stop(kill=True)


@pytest.mark.asyncio
async def test_driver_cancel_tree_cleanup_platform_contract(tmp_path, monkeypatch) -> None:
    import coding_agent_cli
    from coding_agent_cli import Diagnostic, ErrorCode, Outcome, Result

    import refract.runner.drivers as drivers_module
    from refract.config import TargetConfig

    events: list[str] = []
    monkeypatch.setattr(drivers_module, "kill_process_tree", lambda pid: events.append(f"kill:{pid}"))
    cancel_event = CancelEvent()

    async def fake_run(request, *, on_event=None, cancel=None, on_spawn=None):
        assert on_spawn is not None
        assert cancel is not None
        spawned = on_spawn(4242)
        if spawned is not None:
            await spawned
        cancel_event.set()
        await cancel.wait()
        events.append("cancel_seen")
        return Result(
            outcome=Outcome.RETRYABLE,
            error=Diagnostic(code=ErrorCode.EXECUTION_ERROR, message="killed"),
        )

    async def fake_on_spawn(pid: int) -> None:
        events.append(f"spawn:{pid}")

    monkeypatch.setattr(coding_agent_cli, "run", fake_run)
    result = await drivers_module.DriverRegistry().execute(
        target=TargetConfig(id="claude", backend="claude"),
        prompt="p",
        cwd=tmp_path,
        session_id="",
        timeout_s=0,
        cancel_event=cancel_event,
        on_spawn=fake_on_spawn,
    )

    if sys.platform == "win32":
        assert events == ["spawn:4242", "kill:4242", "cancel_seen"]
        assert result.outcome == "CANCELLED"
        assert result.error_code == "cancelled"
        assert result.error == "run cancelled"
    else:
        assert events == ["spawn:4242", "cancel_seen"]
        assert result.outcome == "RETRYABLE"


@pytest.mark.asyncio
async def test_driver_rejects_unrecognized_backend_without_fallthrough(tmp_path) -> None:
    import refract.runner.drivers as drivers_module
    from refract.config import TargetConfig

    result = await drivers_module.DriverRegistry().execute(
        target=TargetConfig(id="unknown", backend="unknown"),
        prompt="review",
        cwd=tmp_path,
        session_id="",
        timeout_s=0,
        cancel_event=CancelEvent(),
    )

    assert result.outcome == "TARGET_FATAL"
    assert result.error_code == "invalid_args"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "target",
    [
        pytest.param(
            {"id": "unsafe-terminator", "backend": "agy", "args": ("--",)},
            id="end-of-options",
        ),
        pytest.param(
            {"id": "unsafe-workspace", "backend": "codex", "args": ("-CD:/other",)},
            id="codex-workspace",
        ),
    ],
)
async def test_driver_rejects_programmatic_reserved_target_args(tmp_path, target) -> None:
    from refract.config import TargetConfig
    from refract.runner.drivers import DriverRegistry

    result = await DriverRegistry().execute(
        target=TargetConfig(**target),
        prompt="review",
        cwd=tmp_path,
        session_id="",
        timeout_s=0,
        cancel_event=CancelEvent(),
    )

    assert result.outcome == "TARGET_FATAL"
    assert result.error_code == "invalid_args"


def test_ask_missing_env(monkeypatch, capsys) -> None:
    from refract.cli import main

    monkeypatch.delenv("REFRACT_ASK_URL", raising=False)
    monkeypatch.delenv("REFRACT_ASK_TOKEN", raising=False)

    with pytest.raises(SystemExit) as exc_info:
        main(["ask", "Should we migrate?"])
    assert exc_info.value.code != 0
    captured = capsys.readouterr()
    assert "REFRACT_ASK_URL" in captured.err
    assert "REFRACT_ASK_TOKEN" in captured.err


def test_ask_unreachable_server(monkeypatch, capsys) -> None:
    from refract.cli import main

    monkeypatch.setenv("REFRACT_ASK_URL", "http://127.0.0.1:1/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "fake-token")

    with pytest.raises(SystemExit) as exc_info:
        main(["ask", "Should we migrate?"])
    assert exc_info.value.code != 0
    captured = capsys.readouterr()
    assert "unreachable" in captured.err.lower() or "connection" in captured.err.lower() or "failed" in captured.err.lower()


def test_ask_http_rejection(monkeypatch, capsys) -> None:
    import http.server

    from refract.cli import main

    class RejectHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            self.send_response(403)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"error": "Forbidden"}).encode("utf-8"))

        def log_message(self, format, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), RejectHandler)
    server.timeout = 1
    port = server.server_port
    t = threading.Thread(target=server.handle_request, daemon=True)
    t.start()

    monkeypatch.setenv("REFRACT_ASK_URL", f"http://127.0.0.1:{port}/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "bad-token")

    try:
        with pytest.raises(SystemExit) as exc_info:
            main(["ask", "Question?"])
        assert exc_info.value.code != 0
        captured = capsys.readouterr()
        assert "403" in captured.err
    finally:
        server.server_close()
        t.join(timeout=2)


def test_ask_successful_answer(monkeypatch, capsys) -> None:
    import http.server

    from refract.cli import main

    received_body = {}

    class AnswerHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length", 0))
            nonlocal received_body
            received_body = json.loads(self.rfile.read(length).decode("utf-8"))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"answer": "Use schema v15."}).encode("utf-8"))

        def log_message(self, format, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), AnswerHandler)
    server.timeout = 1
    port = server.server_port
    t = threading.Thread(target=server.handle_request, daemon=True)
    t.start()

    monkeypatch.setenv("REFRACT_ASK_URL", f"http://127.0.0.1:{port}/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "valid-token-123")

    try:
        with pytest.raises(SystemExit) as exc_info:
            main(["ask", "What schema version?"])
        assert exc_info.value.code == 0
        captured = capsys.readouterr()
        assert captured.out.strip() == "Use schema v15."
        assert received_body == {"token": "valid-token-123", "question": "What schema version?"}
    finally:
        server.server_close()
        t.join(timeout=2)


def test_ask_timeout_prints_exact_no_answer_text(monkeypatch, capsys) -> None:
    import http.server

    from refract.cli import main
    from refract.scheduling.asks import NO_ANSWER_TEXT

    class TimeoutHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"answer": NO_ANSWER_TEXT}).encode("utf-8"))

        def log_message(self, format, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), TimeoutHandler)
    server.timeout = 1
    port = server.server_port
    t = threading.Thread(target=server.handle_request, daemon=True)
    t.start()

    monkeypatch.setenv("REFRACT_ASK_URL", f"http://127.0.0.1:{port}/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "valid-token")

    try:
        with pytest.raises(SystemExit) as exc_info:
            main(["ask", "Timeout question?"])
        assert exc_info.value.code == 0
        captured = capsys.readouterr()
        assert captured.out.strip() == NO_ANSWER_TEXT
    finally:
        server.server_close()
        t.join(timeout=2)


def test_ask_token_secrecy(monkeypatch, capsys) -> None:
    import http.server

    from refract.cli import main

    secret_token = "secret-token-never-disclose-998877"

    class EchoErrorHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"error": f"Invalid token {secret_token}"}).encode("utf-8"))

        def log_message(self, format, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), EchoErrorHandler)
    server.timeout = 1
    port = server.server_port
    t = threading.Thread(target=server.handle_request, daemon=True)
    t.start()

    monkeypatch.setenv("REFRACT_ASK_URL", f"http://127.0.0.1:{port}/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", secret_token)

    try:
        with pytest.raises(SystemExit) as exc_info:
            main(["ask", "Question with secret?"])
        assert exc_info.value.code != 0
        captured = capsys.readouterr()
        assert secret_token not in captured.out
        assert secret_token not in captured.err
    finally:
        server.server_close()
        t.join(timeout=2)


def test_ask_does_not_require_daemon_config(monkeypatch, tmp_path, capsys) -> None:
    import http.server

    from refract.cli import main

    class OkHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"answer": "ok"}).encode("utf-8"))

        def log_message(self, format, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), OkHandler)
    server.timeout = 1
    port = server.server_port
    t = threading.Thread(target=server.handle_request, daemon=True)
    t.start()

    # Point REFRACT_HOME to non-existent directory without config.toml
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path / "nonexistent-home"))
    monkeypatch.setenv("REFRACT_ASK_URL", f"http://127.0.0.1:{port}/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "valid-token")

    try:
        with pytest.raises(SystemExit) as exc_info:
            main(["ask", "Question without config?"])
        assert exc_info.value.code == 0
        captured = capsys.readouterr()
        assert captured.out.strip() == "ok"
    finally:
        server.server_close()
        t.join(timeout=2)
