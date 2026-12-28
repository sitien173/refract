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

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job
from tests.harness import kill_process_tree, process_group_kwargs, refract_command
from tests.launchers import install_launcher
from tests.test_board_cli import TOKEN, FakeDaemon, Result, ask_env, cli_env, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")


def test_the_lock_file_matches_the_test_project() -> None:
    import tomllib

    root = Path(__file__).resolve().parents[1]
    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    lock = tomllib.loads((root / "uv.lock").read_text(encoding="utf-8"))
    locked = next(package for package in lock["package"] if package["name"] == project["project"]["name"])

    assert locked["version"] == project["project"]["version"]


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
        # The file exists before the parent writes the ID into it.
        while not (pid_file.exists() and pid_file.read_text(encoding="utf-8")) and time.monotonic() < deadline:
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


@pytest.mark.parametrize(
    ("home_writable", "codex_found", "exit_code"), [(True, True, 0), (True, False, 1), (False, True, 1)]
)
def test_doctor_checks_prerequisites_and_accepts_partial_profiles(tmp_path, home_writable, codex_found, exit_code) -> None:
    home = tmp_path / "refract"
    home.mkdir()
    (home / "config.toml").write_text(_STATS_CONFIG.replace("PORT", "1"), encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    if codex_found:
        install_launcher(bin_dir, "codex", tmp_path / "never-run.py")
    if not home_writable:
        home.chmod(0o500)
    try:
        result = run_cli("doctor", env={"REFRACT_HOME": str(home), "PATH": str(bin_dir)})
    finally:
        home.chmod(0o700)
    assert result.code == exit_code, result.err
    assert "does not map built-in workflows" not in result.err
    payload = json.loads(result.out)
    assert "git" not in payload
    assert payload["home_writable"] is home_writable
    assert bool(payload["targets"]["primary"]["executable"]) is codex_found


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

