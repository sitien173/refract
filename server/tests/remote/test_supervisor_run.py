"""Supervisor run and reap through the fake ssh: streaming, containment, and crash reaping."""

from __future__ import annotations

import asyncio
import json
import os
import signal
import subprocess
import sys
import time
import uuid
from importlib.resources import files
from pathlib import Path

import pytest

from refract.config.models import RemoteHostConfig
from refract.remote import transport
from refract.remote.transport import (
    LOADER,
    RUN_DIR_TOKEN,
    RemoteError,
    RunControl,
    encode_frame,
    reap,
    run,
)
from refract.runner.processes import kill_process_tree
from tests.launchers import install_launcher

FAKE_TREE = Path(__file__).with_name("fake_tree.py")


@pytest.fixture
def remote(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> RemoteHostConfig:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    return RemoteHostConfig("example", base_dir=str(tmp_path / "remote-base"))


def alive(pid: int) -> bool:
    if os.name == "nt":
        import ctypes

        kernel32 = ctypes.WinDLL("kernel32")  # pyright: ignore[reportAttributeAccessIssue] - Windows only
        handle = kernel32.OpenProcess(0x1000, False, pid)
        if not handle:
            return False
        try:
            code = ctypes.c_ulong()
            kernel32.GetExitCodeProcess(handle, ctypes.byref(code))
            return code.value == 259
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


async def wait_for(predicate, timeout: float = 15) -> bool:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return True
        await asyncio.sleep(0.1)
    return predicate()


async def pids_from(pidfile: Path) -> tuple[int, int]:
    assert await wait_for(pidfile.exists)
    child, grandchild = pidfile.read_text().split()
    return int(child), int(grandchild)


def tree_control(tmp_path: Path, attempt: str, **kwargs) -> RunControl:
    return RunControl(attempt, (sys.executable, str(FAKE_TREE), str(tmp_path / "pids")), str(tmp_path), **kwargs)


@pytest.mark.asyncio
async def test_run_streams_lines_env_stdin_files_and_read_back(remote, tmp_path):
    script = (
        "import os,sys,pathlib;"
        "print('out', sys.stdin.read(), os.environ['X'], flush=True);"
        "print('err', file=sys.stderr, flush=True);"
        "d=pathlib.Path(sys.argv[1]);"
        "print((d/'in.txt').read_text(), flush=True);"
        "(d/'back.txt').write_text('back');"
        "sys.exit(3)"
    )
    lines: list[tuple[str, str]] = []

    async def on_line(stream: str, text: str) -> None:
        lines.append((stream, text))

    spawned: list[int] = []
    control = RunControl("a1", (sys.executable, "-c", script, RUN_DIR_TOKEN), str(tmp_path), env={"X": "value"},
                         files={"in.txt": b"from-file"})
    outcome = await run(remote, control, b"hello", on_line, cancel=None, on_spawn=spawned.append,
                        read_back=("back.txt",))
    assert outcome.returncode == 3
    assert outcome.stop_cause == "exited"
    assert [text for stream, text in lines if stream == "stdout"] == ["out hello value", "from-file"]
    assert ("stderr", "err") in lines
    assert outcome.stderr_tail == "err"
    assert outcome.read_back == {"back.txt": b"back"}
    assert spawned and spawned[0] > 0
    assert not Path(outcome.run_dir).exists()
    assert not (Path(remote.base_dir) / "attempts" / "a1.json").exists()


@pytest.mark.asyncio
async def test_cancel_kills_the_whole_tree(remote, tmp_path):
    cancel = asyncio.Event()

    async def on_line(stream: str, text: str) -> None:
        return None

    task = asyncio.create_task(run(remote, tree_control(tmp_path, "a2"), None, on_line, cancel=cancel))
    child, grandchild = await pids_from(tmp_path / "pids")
    cancel.set()
    outcome = await asyncio.wait_for(task, 30)
    assert outcome.stop_cause == "cancelled"
    assert await wait_for(lambda: not alive(child) and not alive(grandchild))


@pytest.mark.asyncio
async def test_deadline_kills_the_whole_tree(remote, tmp_path):
    async def on_line(stream: str, text: str) -> None:
        return None

    task = asyncio.create_task(run(remote, tree_control(tmp_path, "a3", deadline_s=3), None, on_line, cancel=None))
    child, grandchild = await pids_from(tmp_path / "pids")
    outcome = await asyncio.wait_for(task, 30)
    assert outcome.stop_cause == "timeout"
    assert await wait_for(lambda: not alive(child) and not alive(grandchild))


@pytest.mark.asyncio
async def test_dropped_connection_kills_the_whole_tree(remote, tmp_path, monkeypatch):
    processes: list[asyncio.subprocess.Process] = []
    original = asyncio.create_subprocess_exec

    async def spawn(*args, **kwargs):
        process = await original(*args, **kwargs)
        processes.append(process)
        return process

    monkeypatch.setattr("refract.remote.transport.asyncio.create_subprocess_exec", spawn)

    async def on_line(stream: str, text: str) -> None:
        return None

    task = asyncio.create_task(run(remote, tree_control(tmp_path, "a4"), None, on_line, cancel=None))
    child, grandchild = await pids_from(tmp_path / "pids")
    if os.name == "nt":
        kill_process_tree(processes[0].pid)
    else:
        processes[0].kill()
    with pytest.raises(RemoteError) as error:
        await asyncio.wait_for(task, 30)
    assert error.value.code == "connection_lost"
    assert await wait_for(lambda: not alive(child) and not alive(grandchild))


@pytest.mark.asyncio
async def test_reap_of_unknown_attempt_reports_stopped(remote):
    assert await reap(remote, "missing-attempt") is True


@pytest.mark.skipif(os.name == "nt", reason="On Windows the kill-on-close Job Object ends the tree with the supervisor")
@pytest.mark.asyncio
async def test_reap_kills_tree_left_by_a_killed_supervisor(remote, tmp_path):
    async def on_line(stream: str, text: str) -> None:
        return None

    task = asyncio.create_task(run(remote, tree_control(tmp_path, "a5"), None, on_line, cancel=None))
    child, grandchild = await pids_from(tmp_path / "pids")
    ps = await asyncio.create_subprocess_exec("ps", "-o", "ppid=", "-p", str(child), stdout=asyncio.subprocess.PIPE)
    supervisor = int((await ps.communicate())[0])
    os.kill(supervisor, signal.SIGKILL)
    with pytest.raises(RemoteError):
        await asyncio.wait_for(task, 30)
    assert alive(child)
    assert await reap(remote, "a5") is True
    assert await wait_for(lambda: not alive(child) and not alive(grandchild))


@pytest.mark.skipif(os.name == "nt", reason="Reads the process table with ps")
def test_supervisor_failure_after_spawn_kills_the_tree(tmp_path):
    token = f"refract-orphan-{uuid.uuid4().hex}"
    control = {"op": "run", "attempt_id": "a6", "argv": [sys.executable, "-c", "import time; time.sleep(120)", token],
               "cwd": str(tmp_path), "base_dir": str(tmp_path / "remote-base")}
    source = files("refract.remote").joinpath("supervisor.py").read_bytes()
    frames = encode_frame(source) + encode_frame(json.dumps(control).encode()) + encode_frame(b"")
    process = subprocess.Popen([sys.executable, "-c", LOADER], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL)
    assert process.stdin and process.stdout
    process.stdin.write(frames)
    process.stdin.flush()
    process.stdout.read(int(process.stdout.read(8)))  # the ready frame
    process.stdout.close()  # the spawn report fails, as when ssh dies right after launch
    process.stdin.write(encode_frame(b""))
    process.stdin.close()
    process.wait(30)
    listing = subprocess.run(["ps", "-eo", "args"], capture_output=True, text=True, check=True).stdout
    assert token not in listing


def test_supervisor_does_not_start_the_cli_without_go(tmp_path):
    ran = tmp_path / "ran"
    control = {"op": "run", "attempt_id": "a7", "argv": [sys.executable, "-c", f"open({str(ran)!r}, 'w').close()"],
               "cwd": str(tmp_path), "base_dir": str(tmp_path / "remote-base")}
    source = files("refract.remote").joinpath("supervisor.py").read_bytes()
    frames = encode_frame(source) + encode_frame(json.dumps(control).encode()) + encode_frame(b"")
    result = subprocess.run([sys.executable, "-c", LOADER], input=frames, capture_output=True, timeout=30, check=False)
    assert b'"t": "ready"' in result.stdout
    assert b'"stop_cause": "channel_closed"' in result.stdout
    assert not ran.exists()


def stalled_ssh(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> RemoteHostConfig:
    """An ssh that never reads its stdin, so a large request upload cannot flush."""
    bin_dir = tmp_path / "stall-bin"
    bin_dir.mkdir()
    script = tmp_path / "stall_ssh.py"
    script.write_text("import time\ntime.sleep(8)\n", encoding="utf-8")
    install_launcher(bin_dir, "ssh", script)
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    return RemoteHostConfig("example", base_dir=str(tmp_path / "remote-base"))


async def ignore_line(stream: str, text: str) -> None:
    return None


@pytest.mark.asyncio
async def test_stalled_upload_ends_at_the_attempt_deadline(tmp_path, monkeypatch):
    remote = stalled_ssh(tmp_path, monkeypatch)
    monkeypatch.setattr(transport, "_CANCEL_GRACE_S", 0.0)
    monkeypatch.setattr(transport, "_REPORT_SLACK_S", 0.0)
    control = RunControl("a8", (sys.executable, "-c", "pass"), str(tmp_path), files={"big": b"x" * (8 << 20)},
                         deadline_s=0.5)
    started = time.monotonic()
    with pytest.raises(TimeoutError):
        await asyncio.wait_for(run(remote, control, None, ignore_line, cancel=None), 30)
    if os.name != "nt":
        assert time.monotonic() - started < 6


@pytest.mark.asyncio
async def test_cancel_ends_a_stalled_upload(tmp_path, monkeypatch):
    remote = stalled_ssh(tmp_path, monkeypatch)
    cancel = asyncio.Event()
    control = RunControl("a9", (sys.executable, "-c", "pass"), str(tmp_path), files={"big": b"x" * (8 << 20)})
    task = asyncio.create_task(run(remote, control, None, ignore_line, cancel=cancel))
    await asyncio.sleep(0.5)
    started = time.monotonic()
    cancel.set()
    outcome = await asyncio.wait_for(task, 30)
    assert outcome.stop_cause == "cancelled"
    if os.name != "nt":
        assert time.monotonic() - started < 6
