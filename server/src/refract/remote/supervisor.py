"""Transient supervisor, executed on the remote host using Python 3.10+."""

import base64
import http.client
import json
import os
import platform
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path


def frame_read():
    size = int(sys.stdin.buffer.read(8))
    return sys.stdin.buffer.read(size)


def version(argv):
    try:
        result = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10, check=False)
        return result.stdout.removesuffix("\n") if result.returncode == 0 else ""
    except (OSError, subprocess.SubprocessError):
        return ""


def probe(control):
    root = None
    if control.get("path"):
        root = version(["git", "-C", control["path"], "rev-parse", "--show-toplevel"])
        if not root:
            raise ValueError("Project is not a Git repository")
    backends = {}
    for name in control.get("backends", []):
        cli = shutil.which(name)
        backends[name] = {"present": cli is not None, "path": cli or "", "version": version([cli, "--version"]) if cli else ""}
    return {"os": os.name, "platform": platform.platform(), "python": platform.python_version(),
            "git": version(["git", "--version"]), "git_root": root, "backends": backends}


def read(control):
    root = Path(control["root"]).resolve()
    git_root = version(["git", "-C", str(root), "rev-parse", "--show-toplevel"])
    if not git_root or Path(git_root).resolve() != root:
        raise ValueError("Project is not a Git root")
    files = {}
    for name in control["names"]:
        relative = Path(name)
        if relative.is_absolute() or ".." in relative.parts:
            raise ValueError("Invalid file name")
        path = (root / relative).resolve()
        if not path.is_relative_to(root):
            raise ValueError("Invalid file name")
        try:
            with path.open("rb") as file:
                data = file.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024:
                raise FileTooLarge("File exceeds 1 MiB")
            files[name] = base64.b64encode(data).decode("ascii")
        except FileNotFoundError:
            files[name] = None
    return {"files": files}


class FileTooLarge(Exception):
    pass


RUN_DIR_TOKEN = "@@REFRACT_RUN_DIR@@"
_write_lock = threading.Lock()


def emit(message):
    payload = json.dumps(message).encode("utf-8")
    with _write_lock:
        sys.stdout.buffer.write(f"{len(payload):08d}".encode("ascii") + payload)
        sys.stdout.buffer.flush()


def safe_child(base, name):
    relative = Path(name)
    if relative.is_absolute() or ".." in relative.parts or not relative.parts:
        raise ValueError("Invalid file name")
    return base / relative


def proc_start(pid):
    """A start-time signature that changes when a PID is reused, or None when the process is gone."""
    if os.name == "nt":
        return _win_start(pid)
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19]
    except (OSError, IndexError):
        pass
    try:
        result = subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.SubprocessError):
        return None
    return result.stdout.strip() or None


def _kernel32():
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)  # pyright: ignore[reportAttributeAccessIssue] - Windows only
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    return ctypes, wintypes, kernel32


def _win_start(pid):
    ctypes, wintypes, kernel32 = _kernel32()
    handle = kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return None
    try:
        times = [wintypes.FILETIME() for _ in range(4)]
        code = wintypes.DWORD()
        if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)) or code.value != 259:  # STILL_ACTIVE
            return None
        if not kernel32.GetProcessTimes(handle, *[ctypes.byref(t) for t in times]):
            return None
        return f"{times[0].dwHighDateTime}:{times[0].dwLowDateTime}"
    finally:
        kernel32.CloseHandle(handle)


class _WinJob:
    """A kill-on-close Job Object; the child is assigned while suspended, before it runs."""

    def __init__(self):
        ctypes, wintypes, kernel32 = _kernel32()

        class BasicLimits(ctypes.Structure):
            _fields_ = [  # noqa: RUF012 - ctypes reads _fields_ from the class
                ("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
                        ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                        ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
                        ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
                        ("SchedulingClass", wintypes.DWORD)]

        class IoCounters(ctypes.Structure):
            _fields_ = [  # noqa: RUF012 - ctypes reads _fields_ from the class
                (name, ctypes.c_uint64) for name in ("a", "b", "c", "d", "e", "f")]

        class ExtendedLimits(ctypes.Structure):
            _fields_ = [  # noqa: RUF012 - ctypes reads _fields_ from the class
                ("BasicLimitInformation", BasicLimits), ("IoInfo", IoCounters),
                        ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
                        ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t)]

        self._ctypes, self._kernel32 = ctypes, kernel32
        self.handle = kernel32.CreateJobObjectW(None, None)
        if not self.handle:
            raise OSError("CreateJobObject failed")
        limits = ExtendedLimits()
        limits.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel32.SetInformationJobObject(self.handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
            raise OSError("SetInformationJobObject failed")

    def assign_and_resume(self, process):
        handle = int(process._handle)
        if not self._kernel32.AssignProcessToJobObject(self.handle, handle):
            raise OSError("AssignProcessToJobObject failed")
        ntdll = self._ctypes.WinDLL("ntdll")  # pyright: ignore[reportAttributeAccessIssue] - Windows only
        if ntdll.NtResumeProcess(handle) != 0:
            raise OSError("NtResumeProcess failed")

    def kill(self):
        self._kernel32.TerminateJobObject(self.handle, 1)


def _start(argv, cwd, env):
    kwargs = {"cwd": cwd, "env": env, "stdin": subprocess.PIPE, "stdout": subprocess.PIPE, "stderr": subprocess.PIPE}
    if os.name != "nt":
        return subprocess.Popen(argv, start_new_session=True, **kwargs), None
    job = _WinJob()
    process = subprocess.Popen(argv, creationflags=0x4 | 0x200, **kwargs)  # CREATE_SUSPENDED | NEW_PROCESS_GROUP
    try:
        job.assign_and_resume(process)
    except OSError:
        process.kill()
        process.wait()
        raise
    return process, job


def _kill_tree(process, job):
    if job is not None:
        job.kill()
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except OSError:
        return
    try:
        process.wait(3)
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except OSError:
        pass


def install_shim(run_dir, name, env):
    """Put `refract` launchers for the ask shim in run_dir/name and that folder first on PATH.

    POSIX shells and Git Bash on Windows run the sh launcher. On Windows, cmd and PowerShell find refract.cmd
    through PATHEXT and skip the file with no extension.
    """
    folder = safe_child(run_dir, name)
    script = folder / "refract_shim.py"
    launcher = folder / "refract"
    python, shim = Path(sys.executable).as_posix(), script.as_posix()
    launcher.write_bytes(f'#!/bin/sh\nexec {shlex.quote(python)} {shlex.quote(shim)} "$@"\n'.encode())
    launcher.chmod(0o700)
    if os.name == "nt":
        (folder / "refract.cmd").write_text(f'@"{sys.executable}" "{script}" %*\r\n')
    env["PATH"] = str(folder) + os.pathsep + env.get("PATH", "")


def _pump(stream, name, tail):
    for raw in iter(stream.readline, b""):
        text = raw.decode("utf-8", "replace").rstrip("\r\n")
        if name == "stderr":
            tail.append(text)
            del tail[:-20]
        emit({"t": "line", "s": name, "d": text})
    stream.close()


def run(control):
    base = Path(os.path.expanduser(control["base_dir"]))
    attempt = control["attempt_id"]
    if not attempt.replace("-", "").isalnum():
        raise ValueError("Invalid attempt id")
    run_dir = base / "runs" / attempt
    run_dir.mkdir(parents=True, exist_ok=True)
    marker = base / "attempts" / f"{attempt}.json"
    marker.parent.mkdir(parents=True, exist_ok=True)
    try:
        for name, encoded in control.get("files", {}).items():
            path = safe_child(run_dir, name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(base64.b64decode(encoded))
        argv = [arg.replace(RUN_DIR_TOKEN, str(run_dir)) for arg in control["argv"]]
        env = {**os.environ, **control.get("env", {}), "REFRACT_ATTEMPT_ID": attempt}
        if control.get("shim"):
            install_shim(run_dir, control["shim"], env)
        stdin_data = frame_read()
        # The daemon counts the attempt as started before it sends the empty go frame, so no go means no run.
        emit({"t": "ready"})
        if sys.stdin.buffer.read(8) != b"00000000":
            return {"t": "exit", "returncode": None, "stop_cause": "channel_closed", "stderr_tail": "",
                    "run_dir": str(run_dir), "read_back": {}}
        process, job = _start(argv, control["cwd"], env)
        try:
            return _supervise(process, job, control, run_dir, marker, stdin_data)
        except BaseException:
            _kill_tree(process, job)
            raise
    finally:
        shutil.rmtree(run_dir, ignore_errors=True)
        try:
            marker.unlink()
        except OSError:
            pass


def _supervise(process, job, control, run_dir, marker, stdin_data):
    marker.write_text(json.dumps({"pid": process.pid, "start": proc_start(process.pid)}))
    emit({"t": "spawn", "pid": process.pid, "supervisor_pid": os.getpid()})
    closed = threading.Event()

    def watch_channel():
        while sys.stdin.buffer.read(65536):
            pass
        closed.set()

    tail = []
    threading.Thread(target=watch_channel, daemon=True).start()
    pumps = [threading.Thread(target=_pump, args=(process.stdout, "stdout", tail)),
             threading.Thread(target=_pump, args=(process.stderr, "stderr", tail))]
    for pump in pumps:
        pump.start()

    def feed():
        assert process.stdin is not None
        try:
            if stdin_data:
                process.stdin.write(stdin_data)
            process.stdin.close()
        except OSError:
            pass

    threading.Thread(target=feed, daemon=True).start()
    deadline = control.get("deadline_s")
    limit = time.monotonic() + deadline if deadline else None
    stop_cause = "exited"
    while process.poll() is None:
        if closed.is_set():
            stop_cause = "channel_closed"
        elif limit is not None and time.monotonic() >= limit:
            stop_cause = "timeout"
        if stop_cause != "exited":
            _kill_tree(process, job)
            break
        time.sleep(0.05)
    if stop_cause == "exited" and job is None:
        # The CLI exited; its descendants in the group must not outlive the attempt.
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except OSError:
            pass
    elif stop_cause == "exited" and job is not None:
        job.kill()
    returncode = process.wait()
    for pump in pumps:
        pump.join(10)
    read_back = {}
    for name in control.get("read_back", []):
        try:
            read_back[name] = base64.b64encode(safe_child(run_dir, name).read_bytes()).decode("ascii")
        except OSError:
            continue
    return {"t": "exit", "returncode": returncode, "stop_cause": stop_cause, "stderr_tail": "\n".join(tail),
            "run_dir": str(run_dir), "read_back": read_back}


def reap(control):
    base = Path(os.path.expanduser(control["base_dir"]))
    attempt = control["attempt_id"]
    if not attempt.replace("-", "").isalnum():
        raise ValueError("Invalid attempt id")
    marker = base / "attempts" / f"{attempt}.json"
    try:
        record = json.loads(marker.read_text())
    except (OSError, ValueError):
        return {"stopped": True}
    pid = int(record["pid"])
    if record.get("start") is not None and proc_start(pid) == record["start"]:
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True, timeout=30, check=False)
        else:
            try:
                os.killpg(pid, signal.SIGKILL)
            except OSError:
                pass
        for _ in range(100):
            if proc_start(pid) != record["start"]:
                break
            time.sleep(0.1)
        else:
            return {"stopped": False}
    shutil.rmtree(base / "runs" / attempt, ignore_errors=True)
    marker.unlink(missing_ok=True)
    return {"stopped": True}


MAX_QUOTA_BYTES = 256 * 1024
# Provider: the env override of the CLI home, its default under the user home, and the login file.
QUOTA_LOGINS = {"claude": ("CLAUDE_CONFIG_DIR", ".claude", ".credentials.json"), "codex": ("CODEX_HOME", ".codex", "auth.json")}


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        # A refused redirect ends as an HTTPError, so the token never goes to another URL.
        return None


def _quota_login(provider):
    variable, default, name = QUOTA_LOGINS[provider]
    override = os.environ.get(variable, "").strip()
    path = (Path(override).expanduser() if override else Path.home() / default) / name
    try:
        data = json.loads(path.read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return None
    holder = data.get("claudeAiOauth" if provider == "claude" else "tokens") if isinstance(data, dict) else None
    if not isinstance(holder, dict):
        return None
    token = holder.get("accessToken" if provider == "claude" else "access_token")
    account = holder.get("account_id")
    token = token.strip() if isinstance(token, str) else ""
    return (token, account.strip() if isinstance(account, str) else "") if token else None


def _agy_usage():
    no_login = {"status": "no_login", "hint": "Run `agy` once on the host"}
    cli = shutil.which("agy")
    if cli is None:
        return no_login
    try:
        result = subprocess.run([cli, "usage", "--json"], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                timeout=20, check=False)
    except subprocess.TimeoutExpired:
        return {"status": "unavailable", "hint": "agy usage timed out"}
    except OSError:
        return {"status": "unavailable", "hint": "failed to run agy"}
    if result.returncode != 0:
        return no_login if "not logged in" in (result.stdout + result.stderr).lower() else {"status": "unavailable", "hint": "agy usage failed"}
    return {"status": "ok", "body": result.stdout}


def quota(control):
    """Raw provider usage from the host's own CLI login. The reply never holds the token."""
    provider = control.get("provider")
    if provider == "antigravity":
        return _agy_usage()
    if provider not in QUOTA_LOGINS:
        raise ValueError("Unknown quota provider")
    login = _quota_login(provider)
    if login is None:
        return {"status": "no_login", "hint": f"Run `{provider}` once on the host"}
    token, account = login
    headers = {"Authorization": "Bearer " + token, "User-Agent": str(control.get("user_agent") or "refract")}
    if provider == "claude":
        headers.update({"Accept": "application/json", "anthropic-beta": "oauth-2025-04-20"})
    else:
        headers["Accept"] = "*/*"
        if account:
            headers["ChatGPT-Account-Id"] = account
    request = urllib.request.Request(str(control["url"]), method="GET", headers=headers)
    try:
        with urllib.request.build_opener(_NoRedirect()).open(request, timeout=5) as response:
            body = response.read(MAX_QUOTA_BYTES + 1)
    except urllib.error.HTTPError as exc:
        exc.close()
        if exc.code == 401:
            return {"status": "login_expired", "hint": f"Run `{provider}` once on the host to refresh the login"}
        return {"status": "unavailable", "hint": f"HTTP {exc.code}"}
    except (OSError, http.client.HTTPException):
        return {"status": "unavailable", "hint": "network error"}
    if len(body) > MAX_QUOTA_BYTES:
        return {"status": "unavailable", "hint": "response too large"}
    return {"status": "ok", "body": body.decode("utf-8", errors="replace")}


def main():
    try:
        control = json.loads(frame_read())
        operation = control.pop("op")
        if operation == "run":
            emit({"ok": True, **run(control)})
            return
        result = {"ok": True, **{"probe": probe, "read": read, "reap": reap, "quota": quota}[operation](control)}
    except FileTooLarge as exc:
        result = {"ok": False, "code": "file_too_large", "message": str(exc)}
    except Exception as exc:  # noqa: BLE001 - convert operation failures into a JSON error frame
        result = {"ok": False, "code": "remote_error", "message": str(exc)}
    emit(result)


main()
