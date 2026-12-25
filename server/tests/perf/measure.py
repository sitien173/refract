"""Measure a Refract server through its public interfaces: startup time, idle memory, and job throughput.

Run from the server directory:

    uv run python -m tests.perf.measure --runs 5 --out ../docs/plans/rust-server-port/perf-baseline.json

REFRACT_BIN selects the server under test, as in tests/harness.py. Without it, the Python server runs.
Each run starts a fresh server on an empty home with fake worker CLIs (tests/launchers.py), measures it, and
stops only the process tree that this tool started.

Metrics per run:

- startup_ms: from the start of the server process to the first successful MCP `initialize` answer on /mcp.
- idle_rss_mb: resident memory (Windows: working set) `--idle-s` seconds after startup. The sum covers the process
  that listens on the MCP port and every descendant of it. The launcher process above it is not counted: the Python
  venv python.exe on Windows is only a shim that starts the interpreter as a child.
- throughput_jobs_per_min: `--jobs` fake-CLI jobs submitted over MCP with max_jobs = 8, until the last one is
  terminal. The time starts before the first submit.
"""

from __future__ import annotations

import argparse
import asyncio
import ctypes
import http.client
import json
import os
import platform
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from mcp.client.session import ClientSession
from mcp.client.streamable_http import streamable_http_client

from tests.harness import NO_NETWORK_ENV, kill_process_tree, process_group_kwargs, refract_command
from tests.launchers import install_launcher

SERVER_DIR = Path(__file__).resolve().parents[2]
E2E_BACKEND = SERVER_DIR / "tests" / "fixtures" / "fake_cli" / "e2e_backend.py"
MAX_JOBS = 8
DEFAULT_JOBS = 50
DEFAULT_IDLE_S = 60.0
STARTUP_TIMEOUT_S = 180.0
JOB_TIMEOUT_S = 600.0
_MIB = 1024 * 1024

_INITIALIZE = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-03-26",
        "capabilities": {},
        "clientInfo": {"name": "refract-perf", "version": "1.0"},
    },
}


# Process table and memory ----------------------------------------------------------------------------------------

if sys.platform == "win32":
    from ctypes import wintypes

    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _psapi = ctypes.WinDLL("psapi", use_last_error=True)

    class _ProcessEntry(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    class _MemoryCounters(ctypes.Structure):
        _fields_ = [
            ("cb", wintypes.DWORD),
            ("PageFaultCount", wintypes.DWORD),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
        ]

    class _FileTime(ctypes.Structure):
        _fields_ = [("low", wintypes.DWORD), ("high", wintypes.DWORD)]

    _kernel32.CreateToolhelp32Snapshot.argtypes = (wintypes.DWORD, wintypes.DWORD)
    _kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    _kernel32.Process32FirstW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ProcessEntry))
    _kernel32.Process32FirstW.restype = wintypes.BOOL
    _kernel32.Process32NextW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ProcessEntry))
    _kernel32.Process32NextW.restype = wintypes.BOOL
    _kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    _kernel32.CloseHandle.restype = wintypes.BOOL
    _kernel32.GetProcessTimes.argtypes = (wintypes.HANDLE, *(ctypes.POINTER(ctypes.c_ulonglong),) * 4)
    _kernel32.GetProcessTimes.restype = wintypes.BOOL
    _kernel32.GetSystemTimes.argtypes = (ctypes.POINTER(_FileTime),) * 3
    _kernel32.GetSystemTimes.restype = wintypes.BOOL
    _psapi.GetProcessMemoryInfo.argtypes = (wintypes.HANDLE, ctypes.POINTER(_MemoryCounters), wintypes.DWORD)
    _psapi.GetProcessMemoryInfo.restype = wintypes.BOOL


def _windows_table() -> dict[int, tuple[int, str]]:
    snapshot = _kernel32.CreateToolhelp32Snapshot(0x2, 0)
    table: dict[int, tuple[int, str]] = {}
    try:
        entry = _ProcessEntry()
        entry.dwSize = ctypes.sizeof(entry)
        found = _kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while found:
            table[int(entry.th32ProcessID)] = (int(entry.th32ParentProcessID), entry.szExeFile)
            found = _kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        _kernel32.CloseHandle(snapshot)
    return table


def _windows_rss(pid: int) -> int | None:
    handle = _kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return None
    try:
        counters = _MemoryCounters()
        counters.cb = ctypes.sizeof(counters)
        if not _psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
            return None
        return int(counters.WorkingSetSize)
    finally:
        _kernel32.CloseHandle(handle)


def _windows_created(pid: int) -> int | None:
    """The creation time of a process in 100 ns steps, or None when it is gone or unreadable."""
    handle = _kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return None
    try:
        created, exited, kernel, user = (ctypes.c_ulonglong() for _ in range(4))
        times = (ctypes.byref(value) for value in (created, exited, kernel, user))
        return int(created.value) if _kernel32.GetProcessTimes(handle, *times) else None
    finally:
        _kernel32.CloseHandle(handle)


def _linux_table() -> dict[int, tuple[int, str]]:
    table: dict[int, tuple[int, str]] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            raw = (entry / "stat").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        name = raw[raw.index("(") + 1 : raw.rindex(")")]
        table[int(entry.name)] = (int(raw[raw.rindex(")") + 1 :].split()[1]), name)
    return table


def _linux_rss(pid: int) -> int | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) * 1024
    except OSError:
        return None
    return None


def _ps_rows() -> dict[int, tuple[int, str, int]]:
    completed = subprocess.run(
        ["ps", "-axo", "pid=,ppid=,rss=,comm="], capture_output=True, text=True, check=False, timeout=30
    )
    rows: dict[int, tuple[int, str, int]] = {}
    for line in completed.stdout.splitlines():
        parts = line.split(None, 3)
        if len(parts) == 4 and all(part.isdigit() for part in parts[:3]):
            rows[int(parts[0])] = (int(parts[1]), parts[3], int(parts[2]) * 1024)
    return rows


def process_table() -> dict[int, tuple[int, str]]:
    """Map each process ID to its parent ID and name."""
    if sys.platform == "win32":
        return _windows_table()
    if sys.platform.startswith("linux"):
        return _linux_table()
    return {pid: (ppid, name) for pid, (ppid, name, _rss) in _ps_rows().items()}


def process_rss(pid: int) -> int | None:
    """Resident bytes of one process (Windows: working set), or None when it is gone or unreadable."""
    if sys.platform == "win32":
        return _windows_rss(pid)
    if sys.platform.startswith("linux"):
        return _linux_rss(pid)
    row = _ps_rows().get(pid)
    return None if row is None else row[2]


def descendants(
    root: int, table: dict[int, tuple[int, str]], created: Callable[[int], int | None] | None = None
) -> list[int]:
    """The processes below `root`.

    Windows keeps the parent ID of a process after the parent ends, and gives that ID to a new process later. A process
    that is older than its parent, or whose age is unknown, is therefore no child. `created` returns the creation time.
    """
    if created is None and sys.platform == "win32":
        created = _windows_created

    def is_child(pid: int, parent: int) -> bool:
        if created is None:
            return True
        child_time, parent_time = created(pid), created(parent)
        return child_time is not None and parent_time is not None and child_time >= parent_time

    found: list[int] = []
    frontier = [root]
    while frontier:
        parent = frontier.pop()
        for pid, (ppid, _name) in table.items():
            if ppid == parent and pid not in found and pid != root and is_child(pid, parent):
                found.append(pid)
                frontier.append(pid)
    return sorted(found)


def listening_pid(port: int) -> int | None:
    """The process that listens on 127.0.0.1:port, or None when the platform tools cannot tell."""
    if sys.platform == "win32":
        completed = subprocess.run(["netstat", "-ano", "-p", "TCP"], capture_output=True, text=True, check=False, timeout=30)
        for line in completed.stdout.splitlines():
            fields = line.split()
            if len(fields) >= 5 and fields[3] == "LISTENING" and fields[1].endswith(f":{port}"):
                return int(fields[4])
        return None
    if sys.platform.startswith("linux"):
        inodes = set()
        for name in ("tcp", "tcp6"):
            try:
                lines = Path(f"/proc/net/{name}").read_text(encoding="utf-8").splitlines()[1:]
            except OSError:
                continue
            for line in lines:
                fields = line.split()
                if fields[3] == "0A" and int(fields[1].rsplit(":", 1)[1], 16) == port:
                    inodes.add(fields[9])
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                for descriptor in (entry / "fd").iterdir():
                    target = os.readlink(descriptor)
                    if target.startswith("socket:[") and target[8:-1] in inodes:
                        return int(entry.name)
            except OSError:
                continue
        return None
    completed = subprocess.run(
        ["lsof", "-nP", f"-iTCP:{port}", "-sTCP:LISTEN", "-t"], capture_output=True, text=True, check=False, timeout=30
    )
    first = completed.stdout.split()
    return int(first[0]) if first else None


def measure_idle_rss(launcher_pid: int, port: int) -> dict[str, Any]:
    """Sum the resident memory of the listening server process and its descendants."""
    table = process_table()
    listener = listening_pid(port)
    scope = "listening process and its descendants"
    if listener is None or listener not in table:
        listener, scope = launcher_pid, "process tree of the started process (the listening process was not found)"
    pids = [listener, *descendants(listener, table)]
    processes = []
    for pid in pids:
        rss = process_rss(pid)
        if rss is not None:
            processes.append({"pid": pid, "name": table.get(pid, (0, ""))[1], "rss_mb": round(rss / _MIB, 2)})
    return {
        "rss_mb": round(sum(item["rss_mb"] for item in processes), 2),
        "scope": scope,
        "has_child_processes": len(processes) > 1,
        "launcher_above_listener": listener != launcher_pid,
        "processes": processes,
    }


def system_cpu_busy_percent(window_s: float = 1.0) -> float | None:
    """Busy share of all CPUs over a short window, or None where the platform gives no counter."""
    if sys.platform == "win32":

        def read() -> tuple[int, int]:
            idle, kernel, user = _FileTime(), _FileTime(), _FileTime()
            _kernel32.GetSystemTimes(ctypes.byref(idle), ctypes.byref(kernel), ctypes.byref(user))
            join = lambda value: (value.high << 32) | value.low
            return join(idle), join(kernel) + join(user)  # kernel time includes idle time

    elif sys.platform.startswith("linux"):

        def read() -> tuple[int, int]:
            fields = [int(item) for item in Path("/proc/stat").read_text(encoding="utf-8").splitlines()[0].split()[1:]]
            return fields[3] + fields[4], sum(fields[:8])

    else:
        return None
    idle_a, total_a = read()
    time.sleep(window_s)
    idle_b, total_b = read()
    total = total_b - total_a
    return None if total <= 0 else round(100.0 * (1 - (idle_b - idle_a) / total), 1)


# One run ---------------------------------------------------------------------------------------------------------


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _config(port: int) -> str:
    profile = 'targets = ["perf"], timeout_s = 120'
    return f"""schema_version = 4

[daemon]
host = "127.0.0.1"
port = {port}
max_jobs = {MAX_JOBS}
default_profile = "perf"
ask_timeout_s = 15

[logging]
level = "WARNING"

[[targets]]
id = "perf"
backend = "claude"
model = "fake-claude"
max_concurrency = {MAX_JOBS}
retry = {{ attempts = 1 }}

[profiles.perf]
advise = {{ {profile} }}
worker = {{ {profile} }}
review = {{ {profile} }}
general = {{ {profile} }}
"""


def _initialize_once(port: int) -> bool:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=2.0)
    try:
        connection.request(
            "POST",
            "/mcp",
            body=json.dumps(_INITIALIZE).encode("utf-8"),
            headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
        )
        response = connection.getresponse()
        body = response.read().decode("utf-8", errors="replace")
        return response.status == 200 and '"result"' in body
    except (OSError, http.client.HTTPException):
        return False
    finally:
        connection.close()


async def _throughput(port: int, repo: Path, jobs: int) -> tuple[float, int]:
    """Submit jobs over MCP and wait for all of them; return the elapsed seconds and the succeeded count."""
    async with (
        streamable_http_client(f"http://127.0.0.1:{port}/mcp") as (read_stream, write_stream),
        ClientSession(read_stream, write_stream) as session,
    ):
        await session.initialize()

        async def call(name: str, arguments: dict[str, Any]) -> dict[str, Any]:
            result = await session.call_tool(name, arguments)
            return json.loads(result.content[0].text)  # type: ignore[union-attr]

        started = time.perf_counter()
        ids = []
        for number in range(jobs):
            submitted = await call(
                "submit",
                {"path": str(repo), "agent": "advise", "prompt": f"Perf job {number}", "session": f"perf-{number}"},
            )
            ids.append(submitted["job"]["id"])
        succeeded = 0
        for job_id in ids:
            waited = await call("wait", {"job_ids": [job_id], "timeout_s": int(JOB_TIMEOUT_S)})
            succeeded += waited["job"]["state"] == "succeeded"
        return time.perf_counter() - started, succeeded


def run_once(work: Path, *, jobs: int, idle_s: float) -> dict[str, Any]:
    home, bin_dir, state, ready, repo = (work / name for name in ("home", "bin", "state", "ready", "repo"))
    for directory in (home, bin_dir, state, ready, repo):
        directory.mkdir(parents=True)
    subprocess.run(["git", "init"], cwd=repo, check=True, capture_output=True)
    install_launcher(bin_dir, "claude", E2E_BACKEND)
    port = _free_port()
    (home / "config.toml").write_text(_config(port), encoding="utf-8")
    environment = os.environ.copy()
    for key in ("REFRACT_ASK_URL", "REFRACT_ASK_TOKEN", "REFRACT_ASK_TIMEOUT_S"):
        environment.pop(key, None)
    environment.update(
        NO_NETWORK_ENV, REFRACT_HOME=str(home),
        E2E_STATE_DIR=str(state), E2E_READY_DIR=str(ready),
        PATH=f"{bin_dir}{os.pathsep}{environment.get('PATH', '')}",
    )
    busy_before = system_cpu_busy_percent()
    command = [*refract_command(), "serve", "--host", "127.0.0.1", "--port", str(port), "--log-file", "-"]
    log = (work / "server.log").open("wb")
    started = time.perf_counter()
    process = subprocess.Popen(
        command, cwd=SERVER_DIR, env=environment, stdout=log, stderr=subprocess.STDOUT, **process_group_kwargs()
    )
    try:
        while not _initialize_once(port):
            if process.poll() is not None:
                raise RuntimeError(f"Server exited with code {process.returncode} before it answered initialize.")
            if time.perf_counter() - started > STARTUP_TIMEOUT_S:
                raise TimeoutError(f"No initialize answer within {STARTUP_TIMEOUT_S} s.")
            time.sleep(0.01)
        startup_ms = (time.perf_counter() - started) * 1000
        time.sleep(idle_s)
        idle = measure_idle_rss(process.pid, port)
        elapsed_s, succeeded = asyncio.run(_throughput(port, repo, jobs))
        if succeeded != jobs:
            raise RuntimeError(f"Only {succeeded} of {jobs} jobs succeeded.")
        return {
            "startup_ms": round(startup_ms, 1),
            "idle": idle,
            "throughput_jobs_per_min": round(jobs / (elapsed_s / 60), 2),
            "throughput_elapsed_s": round(elapsed_s, 2),
            "system_cpu_busy_percent_before_run": busy_before,
        }
    finally:
        kill_process_tree(process.pid)
        try:
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        log.close()


# Command line ----------------------------------------------------------------------------------------------------


def _summary(samples: list[float]) -> dict[str, Any]:
    return {"median": round(statistics.median(samples), 2), "samples": samples}


def _server_description() -> dict[str, Any]:
    configured = os.environ.get("REFRACT_BIN")
    if not configured:
        return {"kind": "python", "python": platform.python_version(), "command": "python -c refract.cli main"}
    command = refract_command()[0]
    return {"kind": "binary", "command": command, "size_bytes": Path(command).stat().st_size}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Measure startup, idle memory, and throughput of the Refract server.")
    parser.add_argument("--runs", type=int, default=5, help="number of fresh server runs")
    parser.add_argument("--out", type=Path, required=True, help="path of the JSON result")
    parser.add_argument("--jobs", type=int, default=DEFAULT_JOBS, help="fake-CLI jobs per run")
    parser.add_argument("--idle-s", type=float, default=DEFAULT_IDLE_S, help="seconds of idle time before the memory reading")
    parser.add_argument("--note", default="", help="measurement conditions to store in the JSON")
    arguments = parser.parse_args(argv)
    if arguments.runs < 1:
        parser.error("--runs must be at least 1")
    refract_command()  # Fails early, with a message that names REFRACT_BIN, when the binary is missing.

    runs: list[dict[str, Any]] = []
    for index in range(arguments.runs):
        with tempfile.TemporaryDirectory(prefix="refract-perf-") as directory:
            run = run_once(Path(directory), jobs=arguments.jobs, idle_s=arguments.idle_s)
        runs.append(run)
        print(
            f"run {index + 1}/{arguments.runs}: startup {run['startup_ms']} ms, idle {run['idle']['rss_mb']} MiB, "
            f"{run['throughput_jobs_per_min']} jobs/min",
            flush=True,
        )
    idle_scope = runs[0]["idle"]["scope"]
    result = {
        "server": _server_description(),
        "os": {
            "system": platform.system(),
            "release": platform.release(),
            "version": platform.version(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
        },
        "recorded_at": datetime.now(UTC).isoformat(),
        "runs": arguments.runs,
        "jobs_per_run": arguments.jobs,
        "max_jobs": MAX_JOBS,
        "idle_s": arguments.idle_s,
        "startup_ms": _summary([run["startup_ms"] for run in runs]),
        "idle_rss_mb": _summary([run["idle"]["rss_mb"] for run in runs]),
        "throughput_jobs_per_min": _summary([run["throughput_jobs_per_min"] for run in runs]),
        "idle_rss_scope": idle_scope,
        "idle_rss_includes_child_processes": any(run["idle"]["has_child_processes"] for run in runs),
        "conditions": {
            "note": arguments.note,
            "system_cpu_busy_percent_before_run": [run["system_cpu_busy_percent_before_run"] for run in runs],
            "throughput_elapsed_s": [run["throughput_elapsed_s"] for run in runs],
            "idle_rss_processes": [run["idle"]["processes"] for run in runs],
            "worker_cli": "fake CLI (tests/fixtures/fake_cli/e2e_backend.py) through tests/launchers.py",
        },
    }
    arguments.out.parent.mkdir(parents=True, exist_ok=True)
    arguments.out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
