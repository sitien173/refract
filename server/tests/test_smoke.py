import asyncio
import json
import os
import subprocess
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
from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job
from tests.harness import kill_process_tree, process_group_kwargs, refract_command
from tests.launchers import install_launcher
from tests.test_board_cli import TOKEN, FakeDaemon, Result, ask_env, cli_env, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")


def test_refract_version_is_1_and_lock_matches_without_dependency_changes() -> None:
    import tomllib

    
    root = Path(__file__).resolve().parents[1]
    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    lock = tomllib.loads((root / "uv.lock").read_text(encoding="utf-8"))
    locked_refract = next(package for package in lock["package"] if package["name"] == "refract")

    assert locked_refract["version"] == project["project"]["version"]


@pytest.mark.python_only
def test_imports() -> None:
    import refract.api.mcp.app
    import refract.cli  # noqa: F401


@pytest.mark.python_only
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


@pytest.mark.python_only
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


@pytest.mark.python_only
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


@pytest.mark.python_only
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


@pytest.mark.python_only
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

    def spying_http(*args, **kwargs):
        if spawned:
            timeout_pids.update(_process_tree_pids(spawned[-1].pid))
        # A fast server can answer before the timeout, so no answer counts here.
        raise ConnectionRefusedError("the test hides the server")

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


@pytest.mark.python_only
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


@pytest.mark.python_only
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


@pytest.mark.python_only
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


# Black-box cases through the command line under test

_STATS_CONFIG = (
    'schema_version = 4\n\n[daemon]\ndefault_profile = "balanced"\nport = PORT\n\n[[targets]]\nid = "primary"\n'
    'backend = "codex"\n\n[profiles.balanced]\nworker = "primary"\n'
)
_STATS = {
    "days": 7, "work_delegated": {"by_state": {"succeeded": 2, "failed": 1}, "worker_hours": 1.256, "success_rate": 0.6667},
    "failover_saves": {"skipped_targets": 1, "retries": 2}, "tokens": {"by_model": {"model": {}}},
    "new_sessions": {"total": 3},
}


def _stats(tmp_path: Path, daemon: FakeDaemon, reply: object, *argv: str, status: int = 200) -> Result:
    (tmp_path / "config.toml").write_text(_STATS_CONFIG.replace("PORT", str(daemon.port)), encoding="utf-8")
    daemon.reply = lambda _request: (status, reply)
    return run_cli("stats", *argv, env={"REFRACT_HOME": str(tmp_path)})


@pytest.mark.parametrize("json_output", [True, False], ids=["json", "text"])
def test_stats_calls_api_and_prints_requested_output(tmp_path, daemon, json_output) -> None:
    raw = b'{ "days": 7 }\n'
    result = _stats(tmp_path, daemon, raw if json_output else _STATS, *(["--json"] if json_output else []))
    assert result.code == 0, result.err
    offset = int(datetime.now().astimezone().utcoffset().total_seconds() // 60)
    assert parse_qs(urlsplit(daemon.requests[0].path).query) == {"days": ["7"], "tz_offset_minutes": [str(offset)]}
    assert result.out == (raw.decode() if json_output else (
        "Work delegated (7 days): 3 jobs; 1.26 worker hours; 66.7% success rate\n"
        "Failover saves: 3\nTokens by model: 1 models\nNew worker sessions: 3\n"
    ))


def test_stats_http_error_reports_status_and_api_error(tmp_path, daemon) -> None:
    result = _stats(tmp_path, daemon, {"error": "bad stats request"}, status=400)
    assert (result.code, result.err) == (1, "Refract stats request failed: HTTP 400: bad stats request\n")


@pytest.mark.parametrize(
    ("body", "message"),
    [(b"{invalid json", "invalid JSON"), (b"{}", "unexpected shape"), (b"[]", "unexpected shape"),
     (b"null", "unexpected shape"), (b'{"work_delegated":{"by_state":1}}', "unexpected shape")],
)
def test_stats_bad_response_exits_nonzero_without_traceback(tmp_path, daemon, body, message) -> None:
    result = _stats(tmp_path, daemon, body)
    assert (result.code, result.out, result.err.count("\n")) == (1, "", 1)
    assert message in result.err


@pytest.mark.parametrize(
    ("config", "needle"),
    [(None, "Missing config file"), ("schema_version = 4\n\n[daemon]\ndefault_profile = 'balanced'\n", "[targets]")],
    ids=["missing", "invalid"],
)
def test_serve_reports_configuration_errors(tmp_path, config, needle) -> None:
    if config is not None:
        (tmp_path / "config.toml").write_text(config, encoding="utf-8")
    # No subcommand serves too.
    for argv in (["serve"], []):
        result = run_cli(*argv, env={"REFRACT_HOME": str(tmp_path)})
        assert result.code == 1
        assert "Configuration error" in result.err and needle in result.err
        assert json.loads(result.err.splitlines()[-1])["error"]["code"] == "config_invalid"


def test_ask_missing_env(tmp_path) -> None:
    result = run_cli("ask", "Should we migrate?", env={"REFRACT_HOME": str(tmp_path)})
    assert (result.code, result.err) == (1, "refract ask requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN.\n")


def test_ask_unreachable_server() -> None:
    env = {"REFRACT_ASK_URL": "http://127.0.0.1:1/ask", "REFRACT_ASK_TOKEN": "fake-token"}
    result = run_cli("ask", "Should we migrate?", env=env)
    assert (result.code, result.err) == (1, "Coordinator connection failed.\n")


@pytest.mark.parametrize("status", [401, 403])
def test_ask_http_rejection_hides_the_token(daemon, status) -> None:
    daemon.reply = lambda _request: (status, {"error": f"Invalid token {TOKEN}"})
    result = run_cli("ask", "Question?", env=ask_env(daemon))
    assert (result.code, result.out) == (1, "")
    assert result.err == f"Coordinator rejected the question: HTTP {status}.\n"


@pytest.mark.parametrize("answer", ["Use schema v15.", "No answer from coordinator; use your best judgment or end with BLOCKED."])
def test_ask_prints_the_answer_without_a_daemon_config(daemon, tmp_path, answer) -> None:
    daemon.reply = lambda _request: (200, {"answer": answer})
    env = {**ask_env(daemon), "REFRACT_HOME": str(tmp_path / "nonexistent-home")}
    result = run_cli("ask", "What schema version?", env=env)
    assert (result.code, result.out) == (0, answer + "\n")
    assert daemon.requests[0].path == "/ask"
    assert daemon.requests[0].json() == {"token": TOKEN, "question": "What schema version?"}


@pytest.mark.parametrize(("stdin", "code", "message"), [
    (b'{"steps": [{"title": "a", "status": "done"}]}', 0, ""),
    (b"nope", 1, "Standard input must be valid UTF-8 JSON.\n"),
    (b"[]", 1, "Standard input must be a JSON object with a 'steps' key.\n"),
])
def test_update_steps_sends_the_list(daemon, stdin, code, message) -> None:
    result = run_cli("update-steps", env=ask_env(daemon), stdin=stdin)
    assert (result.code, result.err) == (code, message)
    assert [request.path for request in daemon.requests] == (["/steps"] if code == 0 else [])


def test_watch_prints_the_line_that_the_docs_pin(tmp_path, daemon) -> None:
    project = tmp_path / "project"
    project.mkdir()
    (tmp_path / "daemon.json").write_text(json.dumps({"token": "t", "host": "127.0.0.1", "port": daemon.port}))
    job = {"project_root": str(project), "agent": "builder", "state": "failed", "result": "private-result"}

    def reply(request):
        if request.path == "/dashboard/api/events":
            return 200, b': connected\ndata: {"job_id": "job-1", "kind": "changed"}\n'
        if request.path.startswith("/dashboard/api/mentions"):
            return 200, {"posts": [], "newest": 0}
        return 200, job

    daemon.reply = reply
    env = cli_env({"REFRACT_HOME": str(tmp_path), "REFRACT_DISABLE": "", "REFRACT_JOB_ID": ""})
    process = subprocess.Popen(
        [*refract_command(), "watch", "--path", str(project)], env=env, stdout=subprocess.PIPE,
        **process_group_kwargs(),
    )
    timer = threading.Timer(60, process.kill)
    timer.start()
    try:
        line = process.stdout.readline().decode().rstrip()
    finally:
        timer.cancel()
        kill_process_tree(process.pid)
        process.wait(timeout=30)
        process.stdout.close()
    assert line == 'refract job job-1 builder failed: call wait(job_ids=["job-1"], timeout_s=0)'


@pytest.mark.parametrize("name", ["REFRACT_DISABLE", "REFRACT_JOB_ID"])
def test_watch_is_silent_when_disabled(name) -> None:
    result = run_cli("watch", env={name: "1"})
    assert (result.code, result.out) == (0, "")


@pytest.mark.asyncio
async def test_workers_do_not_inherit_refract_token(tmp_path, monkeypatch) -> None:
    daemon_process = ContractDaemon(tmp_path)
    seen = tmp_path / "worker-env.txt"
    spy = tmp_path / "spy.py"
    spy.write_text(
        "import os\n"
        f"with open({str(seen)!r}, 'a') as out:\n"
        "    out.write(f\"{os.environ.get('REFRACT_TOKEN', 'absent')}\\n\")\n",
        encoding="utf-8",
    )
    for name in ("claude", "agy", "codex", "pi"):
        install_launcher(daemon_process.bin_dir, name, spy)
    monkeypatch.setenv("REFRACT_TOKEN", "leaked-token")
    daemon_process.start()
    try:
        async with daemon_process.mcp_session() as session:
            job = await call_tool_json(session, "submit", {
                "path": str(daemon_process.repo), "agent": "worker", "prompt": "hello",
            })
            await wait_for_job(session, job["job"]["id"], timeout_s=30)
    finally:
        daemon_process.stop()
    assert set(seen.read_text().split()) == {"absent"}

