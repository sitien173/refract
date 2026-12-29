"""Harness fixtures for black-box contract tests."""

from __future__ import annotations

import asyncio
import atexit
import ctypes
import http.client
import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import time
from collections.abc import AsyncIterator, Iterator, Mapping
from contextlib import asynccontextmanager, suppress
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest
from mcp.client.session import ClientSession
from mcp.client.streamable_http import streamable_http_client

from tests.harness import NO_NETWORK_ENV, kill_process_tree, process_group_kwargs, refract_command
from tests.launchers import install_launcher, install_refract_launcher
from tests.perf.measure import descendants, process_table

SERVER_DIR = Path(__file__).resolve().parents[2]
E2E_BACKEND = SERVER_DIR / "tests" / "fixtures" / "fake_cli" / "e2e_backend.py"


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _render_config(port: int, *, schema_version: bool, extra_toml: str) -> str:
    header = "schema_version = 4\n\n" if schema_version else ""
    content = header + f"""[daemon]
host = "127.0.0.1"
port = {port}
max_jobs = 4
default_profile = "contract"
ask_timeout_s = 15

[logging]
level = "WARNING"

[[targets]]
id = "claude-primary"
backend = "claude"
model = "fake-claude"
retry = {{ attempts = 2, codes = ["service_error"] }}

[[targets]]
id = "claude-secondary"
backend = "claude"
model = "fake-claude-2"
retry = {{ attempts = 1 }}

[[targets]]
id = "agy-nonstream"
backend = "agy"
model = "fake-agy"
retry = {{ attempts = 2, codes = ["service_error"] }}

[[targets]]
id = "codex-primary"
backend = "codex"
model = "fake-codex"
retry = {{ attempts = 1 }}

[[targets]]
id = "codex-retry"
backend = "codex"
model = "fake-codex"
retry = {{ attempts = 2, codes = ["service_error"] }}

[profiles.contract]
advise = {{ targets = ["claude-primary", "claude-secondary"], timeout_s = 30 }}
worker = {{ targets = ["claude-primary", "claude-secondary"], timeout_s = 30 }}
review = {{ targets = ["claude-primary", "claude-secondary"], timeout_s = 30 }}
general = {{ targets = ["claude-primary", "claude-secondary"], timeout_s = 30 }}

[profiles.nonstream]
advise = {{ targets = ["agy-nonstream", "claude-secondary"], timeout_s = 30 }}
worker = {{ targets = ["agy-nonstream", "claude-secondary"], timeout_s = 30 }}
review = {{ targets = ["agy-nonstream", "claude-secondary"], timeout_s = 30 }}
general = {{ targets = ["agy-nonstream", "claude-secondary"], timeout_s = 30 }}

[profiles.codex]
advise = {{ targets = ["codex-primary"], timeout_s = 30 }}
worker = {{ targets = ["codex-primary"], timeout_s = 30 }}
review = {{ targets = ["codex-primary"], timeout_s = 30 }}
general = {{ targets = ["codex-primary"], timeout_s = 30 }}

[profiles.codex-retry]
advise = {{ targets = ["codex-retry"], timeout_s = 30 }}
worker = {{ targets = ["codex-retry"], timeout_s = 30 }}
review = {{ targets = ["codex-retry"], timeout_s = 30 }}
general = {{ targets = ["codex-retry"], timeout_s = 30 }}

[profiles.fallback]
advise = {{ targets = ["claude-secondary", "claude-primary"], timeout_s = 30 }}
worker = {{ targets = ["claude-secondary", "claude-primary"], timeout_s = 30 }}
review = {{ targets = ["claude-secondary", "claude-primary"], timeout_s = 30 }}
general = {{ targets = ["claude-secondary", "claude-primary"], timeout_s = 30 }}
"""
    if extra_toml:
        content += "\n" + extra_toml
    return content


_JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000
_PROCESS_TERMINATE = 0x0001
_PROCESS_SET_QUOTA = 0x0100
_JOB_OBJECT_EXTENDED_LIMIT_INFO = 9
_LIVE_DAEMONS: set[ContractDaemon] = set()

if sys.platform == "win32":
    from ctypes import WinDLL, c_void_p, wintypes

    _kernel32 = WinDLL("kernel32", use_last_error=True)
    _kernel32.CreateJobObjectW.argtypes = (c_void_p, wintypes.LPCWSTR)
    _kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    _kernel32.SetInformationJobObject.argtypes = (wintypes.HANDLE, wintypes.INT, c_void_p, wintypes.DWORD)
    _kernel32.SetInformationJobObject.restype = wintypes.BOOL
    _kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    _kernel32.AssignProcessToJobObject.restype = wintypes.BOOL
    _kernel32.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    _kernel32.TerminateJobObject.restype = wintypes.BOOL
    _kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    _kernel32.CloseHandle.restype = wintypes.BOOL

    class _JobObjectBasicLimitInformation(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_longlong),
            ("PerJobUserTimeLimit", ctypes.c_longlong),
            ("LimitFlags", wintypes.DWORD),
            ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t),
            ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t),
            ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class _IoCounters(ctypes.Structure):
        _fields_ = [
            ("ReadOperationCount", ctypes.c_ulonglong),
            ("WriteOperationCount", ctypes.c_ulonglong),
            ("OtherOperationCount", ctypes.c_ulonglong),
            ("ReadTransferCount", ctypes.c_ulonglong),
            ("WriteTransferCount", ctypes.c_ulonglong),
            ("OtherTransferCount", ctypes.c_ulonglong),
        ]

    class _JobObjectExtendedLimitInformation(ctypes.Structure):
        _fields_ = [
            ("BasicLimitInformation", _JobObjectBasicLimitInformation),
            ("IoInfo", _IoCounters),
            ("ProcessMemoryLimit", ctypes.c_size_t),
            ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t),
            ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]


def _create_kill_on_close_job(process_id: int) -> int | None:
    """Bind a Windows daemon PID to a KILL_ON_JOB_CLOSE job so worker exits kill the tree."""
    if sys.platform != "win32":
        return None
    job = _kernel32.CreateJobObjectW(None, None)
    if not job:
        return None
    limits = _JobObjectExtendedLimitInformation()
    limits.BasicLimitInformation.LimitFlags = _JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    configured = bool(
        _kernel32.SetInformationJobObject(
            job,
            _JOB_OBJECT_EXTENDED_LIMIT_INFO,
            ctypes.byref(limits),
            ctypes.sizeof(limits),
        )
    )
    if not configured:
        _kernel32.CloseHandle(job)
        return None
    process = _kernel32.OpenProcess(_PROCESS_SET_QUOTA | _PROCESS_TERMINATE, False, process_id)
    assigned = bool(process) and bool(_kernel32.AssignProcessToJobObject(job, process))
    if process:
        _kernel32.CloseHandle(process)
    if not assigned:
        _kernel32.CloseHandle(job)
        return None
    return int(job)


def _terminate_and_close_job(job: int) -> None:
    if sys.platform != "win32":
        return
    _kernel32.TerminateJobObject(job, 1)
    _kernel32.CloseHandle(job)


def _stop_live_daemons() -> None:
    for instance in list(_LIVE_DAEMONS):
        try:
            instance.stop(kill=True)
        except Exception as exc:  # noqa: BLE001 - keep cleaning up remaining daemons at exit
            sys.stderr.write(f"Failed to stop contract daemon: {exc}\n")


atexit.register(_stop_live_daemons)


def _wait_for_release(path: Path, timeout_s: float = 10.0) -> None:
    """Wait until no process holds path open.

    On Windows the venv python.exe is a launcher that runs the interpreter as a child, and
    stopping the launcher does not wait for the child to close the database. A rename fails
    with a sharing violation while SQLite still holds the file.
    """
    deadline = time.monotonic() + timeout_s
    probe = path.with_name(path.name + ".release-probe")
    while path.exists() and time.monotonic() < deadline:
        try:
            os.replace(path, probe)
        except PermissionError:
            time.sleep(0.1)
            continue
        os.replace(probe, path)
        return


def doctor_command() -> list[str]:
    return [*refract_command(), "doctor"]


def write_config(
    home: Path, *, port: int, extra_toml: str = "", with_schema_version: bool = True
) -> Path:
    """Write the daemon config.toml in one place.

    schema_version = 4 is written unless with_schema_version=False; only the
    missing-version test passes False.
    """
    config_path = home / "config.toml"
    content = _render_config(
        port,
        schema_version=with_schema_version,
        extra_toml=extra_toml,
    )
    config_path.write_text(content, encoding="utf-8")
    return config_path


@dataclass(slots=True)
class HttpResponse:
    status: int
    headers: dict[str, str]
    body: bytes

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))


BACKEND_CLIS = ("claude", "agy", "codex", "pi")


def _windows_path_without_workers(bin_dir: Path) -> str | None:
    """A PATH of bin_dir, Git, and the system directories, or None when a worker CLI is on it."""
    git = shutil.which("git")
    root = os.environ.get("SystemRoot")
    if git is None or root is None:
        return None
    path = os.pathsep.join([str(bin_dir), str(Path(git).parent), str(Path(root) / "System32"), root])
    return None if any(shutil.which(name, path=path) for name in BACKEND_CLIS) else path


class ContractDaemon:
    """Manages a real subprocess Refract daemon on an ephemeral loopback port.

    workers=False is for a test that runs no worker. Each daemon start probes the worker CLIs, and on Windows the
    fake ones start through PowerShell, which takes seconds. There, the daemon then gets no fake CLI and a PATH on
    which no real one can be found. On POSIX, workers=False changes nothing.
    """

    def __init__(self, tmp_path: Path, *, workers: bool = True) -> None:
        self.tmp_path = tmp_path
        self.home = tmp_path / "refract-home"
        self.home.mkdir(parents=True, exist_ok=True)
        self.bin_dir = tmp_path / "bin"
        self.bin_dir.mkdir(parents=True, exist_ok=True)
        self.state_dir = tmp_path / "e2e-state"
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self.ready_dir = tmp_path / "ready"
        self.ready_dir.mkdir(parents=True, exist_ok=True)
        self.repo = tmp_path / "repo"
        self.repo.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "init"], cwd=self.repo, check=True, capture_output=True)

        self._bare_path = None if workers or sys.platform != "win32" else _windows_path_without_workers(self.bin_dir)
        if self._bare_path is None:
            for name in BACKEND_CLIS:
                install_launcher(self.bin_dir, name, E2E_BACKEND)

        self.port = _free_loopback_port()
        self.config_path = write_config(self.home, port=self.port)
        self.log_file = tmp_path / "daemon.log"
        self.process: subprocess.Popen[bytes] | None = None
        self._job: int | None = None

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    @property
    def mcp_url(self) -> str:
        return f"{self.base_url}/mcp"

    @property
    def db_path(self) -> Path:
        return self.home / "refract.db"

    def ready_file(self, name: str) -> Path:
        return self.ready_dir / name

    def env(self) -> dict[str, str]:
        environment = os.environ.copy()
        for key in ("REFRACT_ASK_URL", "REFRACT_ASK_TOKEN", "REFRACT_ASK_TIMEOUT_S", "REFRACT_TELEGRAM_BOT_TOKEN"):
            environment.pop(key, None)
        environment.update(NO_NETWORK_ENV)
        environment["REFRACT_HOME"] = str(self.home)
        environment["E2E_STATE_DIR"] = str(self.state_dir)
        environment["E2E_READY_DIR"] = str(self.ready_dir)
        environment["PATH"] = self._bare_path or f"{self.bin_dir}{os.pathsep}{environment.get('PATH', '')}"
        return environment

    def start(self, timeout_s: float = 45.0) -> None:
        # Solo startup measures ~7.4s (rt.start probes 3 backends via pwsh.exe);
        # 8 concurrent daemons under xdist all start in 17.0-18.0s on Windows.
        if self.process is not None and self.process.poll() is None:
            return
        command = refract_command()
        # The fake CLIs run "refract ask", which must be the CLI under test and not an installed one.
        install_refract_launcher(self.bin_dir, command[0])
        log_handle = self.log_file.open("ab")
        try:
            self.process = subprocess.Popen(
                [
                    *command,
                    "serve",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    str(self.port),
                    "--log-file",
                    "-",
                ],
                cwd=SERVER_DIR,
                env=self.env(),
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                **process_group_kwargs(),
            )
        finally:
            log_handle.close()
        _LIVE_DAEMONS.add(self)
        try:
            self._job = _create_kill_on_close_job(self.process.pid)
            deadline = time.monotonic() + timeout_s
            last_error: Exception | None = None
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    output = self.log_file.read_text(encoding="utf-8", errors="replace") if self.log_file.exists() else ""
                    raise RuntimeError(
                        f"Daemon exited early with code {self.process.returncode}:\n{output}"
                    )
                try:
                    resp = self.http_request("GET", "/dashboard/api/jobs", timeout=1.0)
                    if resp.status == 200:
                        return
                except OSError as exc:
                    last_error = exc
                time.sleep(0.05)
            output = self.log_file.read_text(encoding="utf-8", errors="replace") if self.log_file.exists() else ""
            raise TimeoutError(f"Daemon did not become ready within {timeout_s}s: {last_error}\n{output}")
        except BaseException:
            self.stop(kill=True)
            raise

    def stop(self, *, kill: bool = False, timeout_s: float = 10.0) -> None:
        _LIVE_DAEMONS.discard(self)
        process, self.process = self.process, None
        job, self._job = self._job, None
        if process is not None:
            if os.name == "nt":
                self._end_windows_tree(process.pid)
                if job is not None:
                    _terminate_and_close_job(job)
                    job = None
                try:
                    process.wait(timeout=timeout_s)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
            else:
                if process.poll() is None:
                    if kill:
                        kill_process_tree(process.pid)
                    else:
                        try:
                            os.killpg(process.pid, signal.SIGTERM)
                        except OSError:
                            process.terminate()
                    try:
                        process.wait(timeout=timeout_s)
                    except subprocess.TimeoutExpired:
                        kill_process_tree(process.pid)
                        process.wait(timeout=5)
                # Reap any child still alive in the daemon's process group after parent exit.
                kill_process_tree(process.pid)
        if job is not None:
            _terminate_and_close_job(job)
        if os.name == "nt":
            _wait_for_release(self.db_path)

    def _end_windows_tree(self, root: int) -> None:
        """End the daemon first, then every process below `root`, also one outside the job (e.g. MSIX pwsh.exe).

        `taskkill /T` ends the workers first. A daemon that still runs then records its job as failed, although a
        crash leaves the job for the next start.
        """
        tree = [*descendants(root, process_table()), root]
        try:
            daemon_pid = int(json.loads((self.home / "daemon.json").read_text(encoding="utf-8"))["pid"])
        except (OSError, ValueError, KeyError, TypeError):
            daemon_pid = root
        for pid in sorted(tree, key=lambda pid: pid != daemon_pid):
            with suppress(OSError):
                os.kill(pid, signal.SIGTERM)  # On Windows this is TerminateProcess.

    def restart(self, *, kill: bool = False) -> None:
        self.stop(kill=kill)
        self.start()

    def http_request(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        headers: Mapping[str, str] | None = None,
        timeout: float = 10.0,
    ) -> HttpResponse:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        try:
            req_headers = dict(headers or {})
            payload: bytes | None = None
            if body is not None:
                if isinstance(body, (dict, list)):
                    payload = json.dumps(body).encode("utf-8")
                    req_headers.setdefault("Content-Type", "application/json")
                elif isinstance(body, str):
                    payload = body.encode("utf-8")
                else:
                    payload = body
            conn.request(method, path, body=payload, headers=req_headers)
            resp = conn.getresponse()
            raw = resp.read()
            resp_headers = {k.lower(): v for k, v in resp.getheaders()}
            return HttpResponse(status=resp.status, headers=resp_headers, body=raw)
        finally:
            conn.close()

    async def async_http_request(
        self,
        method: str,
        path: str,
        *,
        body: Any = None,
        headers: Mapping[str, str] | None = None,
        timeout: float = 10.0,
    ) -> HttpResponse:
        return await asyncio.to_thread(
            self.http_request, method, path, body=body, headers=headers, timeout=timeout
        )

    @asynccontextmanager
    async def mcp_session(self) -> AsyncIterator[ClientSession]:
        async with (
            streamable_http_client(self.mcp_url) as (read_stream, write_stream),
            ClientSession(read_stream, write_stream) as session,
        ):
            await session.initialize()
            yield session

    def query_db(self, sql: str, params: tuple[Any, ...] = ()) -> list[dict[str, Any]]:
        """Read-only SQLite query against the daemon DB for state not yet exposed via MCP/HTTP."""
        uri = f"{self.db_path.resolve().as_uri()}?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
        try:
            rows = conn.execute(sql, params).fetchall()
            return [dict(row) for row in rows]
        finally:
            conn.close()


async def call_tool_json(session: ClientSession, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
    """Call an MCP tool and parse its JSON text response."""
    result = await session.call_tool(name, arguments)
    assert result.content, f"Tool {name} returned empty content"
    text = getattr(result.content[0], "text", "")
    assert text, f"Tool {name} returned non-text content: {result.content[0]}"
    return json.loads(text)


async def wait_for_job(
    session: ClientSession, job_id: str, *, timeout_s: float = 15.0
) -> dict[str, Any]:
    """Call wait using job_ids (Phase 6+) or job_id (Phases 1-5) based on the advertised schema."""
    tools = {t.name: t for t in (await session.list_tools()).tools}
    props = tools["wait"].input_schema.get("properties", {}) if "wait" in tools else {}
    if "job_ids" in props:
        args: dict[str, Any] = {"job_ids": [job_id], "timeout_s": timeout_s}
    else:
        args = {"job_id": job_id, "timeout_s": timeout_s}
    return await call_tool_json(session, "wait", args)


def wait_for_file(path: Path, timeout_s: float = 10.0) -> None:
    """Wait deterministically for a marker file created by a fake CLI."""
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if path.exists():
            return
        time.sleep(0.02)
    raise TimeoutError(f"Marker file {path} did not appear within {timeout_s}s")


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[ContractDaemon]:
    instance = ContractDaemon(tmp_path)
    try:
        instance.start()
        yield instance
    finally:
        instance.stop()


@pytest.fixture
def workerless_daemon(tmp_path: Path) -> Iterator[ContractDaemon]:
    """The daemon for a module that runs no worker: `daemon = contract_conftest.workerless_daemon`."""
    instance = ContractDaemon(tmp_path, workers=False)
    try:
        instance.start()
        yield instance
    finally:
        instance.stop()
