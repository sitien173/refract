"""SSH transport for the transient remote supervisor."""

from __future__ import annotations

import asyncio
import base64
import json
import re
import shutil
from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
from importlib.resources import files
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    # Runtime import would cycle: refract.config.load imports this module.
    from refract.config.models import RemoteHostConfig

_MAX_FRAME = 8 * 1024 * 1024

_LOADER_SOURCE = b'import sys;exec(sys.stdin.buffer.read(int(sys.stdin.buffer.read(8))))'
LOADER = "exec(bytes([" + ",".join(str(c) for c in _LOADER_SOURCE) + "]))"


def encode_frame(payload: bytes) -> bytes:
    return f"{len(payload):08d}".encode("ascii") + payload


# A POSIX shell exits 127 and Windows cmd exits 9009 when it cannot find the command.
_COMMAND_NOT_FOUND = frozenset({127, 9009})


def _python_missing(remote: RemoteHostConfig) -> RemoteError:
    return RemoteError("python_missing", f"python3 is not on PATH on {remote.id}")


class RemoteError(Exception):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


async def call(remote: RemoteHostConfig, op: str, control: dict[str, object], data: bytes = b"", *, timeout_s: float) -> dict[str, object]:
    source = files("refract.remote").joinpath("supervisor.py").read_bytes()
    payload = encode_frame(source) + encode_frame(json.dumps({**control, "op": op}).encode()) + encode_frame(data)
    try:
        process = await asyncio.create_subprocess_exec(*ssh_argv(remote), stdin=asyncio.subprocess.PIPE,
                                                       stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        async def exchange() -> bytes:
            stdin, stdout, stderr = process.stdin, process.stdout, process.stderr
            assert stdin and stdout and stderr

            async def write_input() -> None:
                try:
                    stdin.write(payload)
                    await stdin.drain()
                except (BrokenPipeError, ConnectionResetError):
                    pass
                finally:
                    stdin.close()

            async def drain_stderr() -> None:
                while await stderr.read(65536):
                    pass

            async def read_stdout() -> bytes:
                output = bytearray()
                while chunk := await stdout.read(65536):
                    output.extend(chunk)
                    if len(output) > _MAX_FRAME:
                        raise RemoteError("response_too_large", "Remote response exceeds 8 MiB")
                    if len(output) >= 8 and int(output[:8]) + 8 > _MAX_FRAME:
                        raise RemoteError("response_too_large", "Remote response exceeds 8 MiB")
                return bytes(output)

            tasks = [asyncio.create_task(write_input()), asyncio.create_task(drain_stderr()),
                     asyncio.create_task(read_stdout())]
            try:
                await asyncio.gather(*tasks)
                await process.wait()
                return tasks[2].result()
            finally:
                for task in tasks:
                    if not task.done():
                        task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)

        try:
            stdout = await asyncio.wait_for(exchange(), timeout_s)
        except BaseException:
            if process.returncode is None:
                process.kill()
            # A paused reader never sees EOF, and process.wait() waits for the pipes; drain them first.
            await asyncio.wait_for(asyncio.gather(_discard(process.stdout), _discard(process.stderr)), 5)
            await process.wait()
            raise
        if process.returncode in _COMMAND_NOT_FOUND:
            raise _python_missing(remote)
        if process.returncode:
            raise RemoteError("ssh_failed", "SSH connection failed")
        size = int(stdout[:8])
        if len(stdout) != size + 8:
            raise ValueError("Invalid frame")
        result = json.loads(stdout[8:])
        if not result.get("ok"):
            raise RemoteError(result.get("code", "remote_error"), result.get("message", "Remote error"))
        return result
    except (OSError, ValueError, TimeoutError) as exc:
        raise RemoteError("ssh_failed", "Remote call failed") from exc


RUN_DIR_TOKEN = "@@REFRACT_RUN_DIR@@"
_MAX_RUN_FRAME = 32 * 1024 * 1024
# After cancel closes the channel, the supervisor gets this long to kill the tree and report.
_CANCEL_GRACE_S = 15.0
# Past the deadline and the cancel grace, the supervisor gets this long to send its final report.
_REPORT_SLACK_S = 30.0
# ssh reports the remote port it allocated for -R 0, or the server's refusal, within this time.
_TUNNEL_WAIT_S = 15.0
_ALLOCATED = re.compile(rb"Allocated port (\d+) for remote forward")
_REFUSED = b"remote port forwarding failed"
_ASK_ENV_PREFIX = "REFRACT_ASK_"
SHIM_DIR = "refract-bin"


@dataclass(frozen=True)
class RunControl:
    """One remote CLI launch. `RUN_DIR_TOKEN` in argv becomes the remote run directory."""

    attempt_id: str
    argv: tuple[str, ...]
    cwd: str
    env: Mapping[str, str] = field(default_factory=dict, repr=False)
    files: Mapping[str, bytes] = field(default_factory=dict, repr=False)
    deadline_s: float | None = None


@dataclass(frozen=True)
class RunOutcome:
    returncode: int | None
    stop_cause: str
    stderr_tail: str
    run_dir: str
    read_back: Mapping[str, bytes] = field(default_factory=dict)
    tunnel_refused: bool = False


async def _read_frame(stream: asyncio.StreamReader) -> dict[str, object] | None:
    try:
        header = await stream.readexactly(8)
    except asyncio.IncompleteReadError:
        return None
    size = int(header)
    if size > _MAX_RUN_FRAME:
        raise RemoteError("response_too_large", "Remote frame exceeds 32 MiB")
    try:
        return json.loads(await stream.readexactly(size))
    except asyncio.IncompleteReadError:
        return None


async def run(
    remote: RemoteHostConfig,
    control: RunControl,
    stdin: bytes | None,
    on_line: Callable[[str, str], Awaitable[None]],
    *,
    cancel: asyncio.Event | None,
    on_spawn: Callable[[int], Awaitable[None] | None] | None = None,
    reverse_port: int | None = None,
    read_back: tuple[str, ...] = (),
    on_launch: Callable[[], None] | None = None,
) -> RunOutcome:
    """Run argv on the remote host and stream its lines. Closing the channel kills the remote tree.

    The supervisor starts the CLI only after this side answers its `ready` frame. `on_launch` runs just before that
    answer: from then on, a lost connection may leave a CLI that ran.

    With `reverse_port`, ssh forwards a remote loopback port to that local port, and the worker gets the ask
    env for the remote port and the `refract` shim. When the server refuses the tunnel, the worker runs without
    the ask env and the outcome says so.
    """
    source = files("refract.remote").joinpath("supervisor.py").read_bytes()
    try:
        process = await asyncio.create_subprocess_exec(
            *ssh_argv(remote, reverse_port=reverse_port), stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        )
    except OSError as exc:
        raise RemoteError("ssh_failed", "Remote call failed") from exc
    assert process.stdin and process.stdout and process.stderr
    channel = process.stdin
    cancelled = False
    allocated: asyncio.Future[int | None] = asyncio.get_running_loop().create_future()

    async def close_channel() -> None:
        if not channel.is_closing():
            channel.close()

    async def watch_cancel() -> None:
        nonlocal cancelled
        if cancel is None:
            return
        await cancel.wait()
        cancelled = True
        if channel.transport.get_write_buffer_size():
            # A stalled upload never flushes, so close() would wait on it: drop the data and end ssh.
            channel.transport.abort()
            if process.returncode is None:
                process.kill()
        await close_channel()

    watcher = asyncio.create_task(watch_cancel())
    stderr_drain = asyncio.create_task(_watch_stderr(process.stderr, allocated))
    tunnel_refused = False
    try:
        env, extra = dict(control.env), {}
        if reverse_port is not None:
            try:
                port = await asyncio.wait_for(asyncio.shield(allocated), _TUNNEL_WAIT_S)
            except TimeoutError:
                port = None
            tunnel_refused = port is None
            env = _tunnel_env(env, port)
            extra = {f"{SHIM_DIR}/refract_shim.py": files("refract.remote").joinpath("ask_shim.py").read_bytes()}
        message = {
            "op": "run", "attempt_id": control.attempt_id, "argv": list(control.argv), "cwd": control.cwd,
            "env": env, "deadline_s": control.deadline_s, "base_dir": remote.base_dir,
            "files": {name: base64.b64encode(data).decode("ascii") for name, data in {**control.files, **extra}.items()},
            "read_back": list(read_back), "shim": SHIM_DIR if extra else None,
        }
        request = encode_frame(source) + encode_frame(json.dumps(message).encode()) + encode_frame(stdin or b"")
        limit = None if control.deadline_s is None else control.deadline_s + _CANCEL_GRACE_S + _REPORT_SLACK_S
        final = await asyncio.wait_for(_exchange(channel, process.stdout, request, on_line, on_spawn, on_launch), limit)
    except (BrokenPipeError, ConnectionResetError) as exc:
        final = None
        if not cancelled:
            # ssh that could not start python3 exits at once and breaks the upload pipe.
            with suppress(TimeoutError):
                await asyncio.wait_for(process.wait(), 5)
            if process.returncode in _COMMAND_NOT_FOUND:
                raise _python_missing(remote) from exc
            raise RemoteError("connection_lost", "Remote connection was lost") from exc
    except BaseException:
        await close_channel()
        if process.returncode is None:
            process.kill()
        await asyncio.wait_for(asyncio.gather(_discard(process.stdout), stderr_drain, return_exceptions=True), 5)
        await process.wait()
        raise
    finally:
        watcher.cancel()
        await asyncio.gather(watcher, return_exceptions=True)
    await close_channel()
    try:
        await asyncio.wait_for(process.wait(), _CANCEL_GRACE_S)
    except TimeoutError:
        process.kill()
        await process.wait()
    await asyncio.gather(stderr_drain, return_exceptions=True)
    if final is None and not cancelled and process.returncode in _COMMAND_NOT_FOUND:
        raise _python_missing(remote)
    if final is None and cancelled:
        return RunOutcome(returncode=None, stop_cause="cancelled", stderr_tail="", run_dir="",
                          tunnel_refused=tunnel_refused)
    if final is None:
        raise RemoteError("connection_lost", "Remote connection was lost")
    if not final.get("ok"):
        raise RemoteError(str(final.get("code", "remote_error")), str(final.get("message", "Remote error")))
    stop_cause = str(final["stop_cause"])
    if stop_cause == "channel_closed" and cancelled:
        stop_cause = "cancelled"
    returncode = final.get("returncode")
    raw_back = final.get("read_back")
    back_items = raw_back.items() if isinstance(raw_back, dict) else ()
    return RunOutcome(
        returncode=returncode if isinstance(returncode, int) else None,
        stop_cause=stop_cause,
        stderr_tail=str(final.get("stderr_tail", "")),
        run_dir=str(final.get("run_dir", "")),
        read_back={str(k): base64.b64decode(str(v)) for k, v in back_items},
        tunnel_refused=tunnel_refused,
    )


def _tunnel_env(env: dict[str, str], port: int | None) -> dict[str, str]:
    """Point the ask URL at the forwarded remote port, or drop the ask env when there is no tunnel."""
    if port is None:
        return {key: value for key, value in env.items() if not key.startswith(_ASK_ENV_PREFIX)}
    if not any(key.startswith(_ASK_ENV_PREFIX) for key in env):
        return env
    return {**env, "REFRACT_ASK_URL": f"http://127.0.0.1:{port}/ask"}


async def _watch_stderr(stderr: asyncio.StreamReader, allocated: asyncio.Future[int | None]) -> None:
    """Drain ssh stderr and resolve `allocated` with the port ssh reports for -R 0, or None."""
    seen = b""
    while chunk := await stderr.read(65536):
        if allocated.done():
            continue
        seen = (seen + chunk)[-4096:]
        if match := _ALLOCATED.search(seen):
            allocated.set_result(int(match[1]))
        elif _REFUSED in seen:
            allocated.set_result(None)
    if not allocated.done():
        allocated.set_result(None)


async def _exchange(
    channel: asyncio.StreamWriter,
    stdout: asyncio.StreamReader,
    request: bytes,
    on_line: Callable[[str, str], Awaitable[None]],
    on_spawn: Callable[[int], Awaitable[None] | None] | None,
    on_launch: Callable[[], None] | None,
) -> dict[str, object] | None:
    """Upload the request, answer the supervisor's `ready` with an empty `go` frame, and stream to the end."""
    channel.write(request)
    await channel.drain()
    frame = await _read_frame(stdout)
    if frame is None or frame.get("t") != "ready":
        return frame
    if on_launch is not None:
        on_launch()
    channel.write(encode_frame(b""))
    await channel.drain()
    return await _consume(stdout, on_line, on_spawn)


async def _consume(
    stdout: asyncio.StreamReader,
    on_line: Callable[[str, str], Awaitable[None]],
    on_spawn: Callable[[int], Awaitable[None] | None] | None,
) -> dict[str, object] | None:
    while (frame := await _read_frame(stdout)) is not None:
        kind = frame.get("t")
        if kind == "line":
            await on_line(str(frame["s"]), str(frame["d"]))
        elif kind == "spawn":
            if on_spawn is not None:
                result = on_spawn(int(str(frame["pid"])))
                if result is not None:
                    await result
        else:
            return frame
    return None


async def reap(remote: RemoteHostConfig, attempt_id: str) -> bool:
    """Kill a recorded remote attempt; True once it is confirmed stopped or was already gone."""
    result = await call(remote, "reap", {"attempt_id": attempt_id, "base_dir": remote.base_dir}, timeout_s=60)
    return bool(result.get("stopped"))


async def _discard(stream: asyncio.StreamReader | None) -> None:
    while stream is not None and await stream.read(65536):
        pass


def ssh_argv(remote: RemoteHostConfig, *, reverse_port: int | None = None) -> list[str]:
    ssh = shutil.which("ssh")
    if ssh is None:
        raise FileNotFoundError("ssh")
    argv = [ssh, "-o", "BatchMode=yes"]
    if reverse_port is not None:
        # The allocated-port line is an INFO message; a refused forward must not end the session.
        argv += ["-o", "LogLevel=INFO", "-o", "ExitOnForwardFailure=no", "-R", f"0:127.0.0.1:{reverse_port}"]
    return argv + [remote.ssh_profile or remote.id, "--", f'python3 -c "{LOADER}"']
