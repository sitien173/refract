"""The coding_agent_cli Executor that runs one attempt's launch on the project host through the supervisor."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable, Mapping
from pathlib import Path
from typing import Literal

from coding_agent_cli import ExecOutcome, ExecSpec

from refract.config.models import RemoteHostConfig
from refract.logging_setup import get_logger
from refract.remote.probe import ProbeCache
from refract.remote.transport import RUN_DIR_TOKEN, RemoteError, RunControl, reap, run

log = get_logger("remote")


class SshExecutor:
    """One attempt on one host. `started` turns True once the remote CLI may run; `failure` holds a transport error.

    Files under the library temp folder and under Refract's `run_dir` go to the remote run folder, the latter in
    `refract/`. `tunnel_refused` turns True when the server refused the reverse tunnel for `reverse_port`.
    """

    def __init__(
        self, remote: RemoteHostConfig, attempt_id: str, cwd: str, *, probes: ProbeCache,
        reverse_port: int | None = None, run_dir: Path | None = None,
    ) -> None:
        self.remote = remote
        self.attempt_id = attempt_id
        self.cwd = cwd
        self.started = False
        self.failure: RemoteError | None = None
        self.tunnel_refused = False
        self._probes = probes
        self._reverse_port = reverse_port
        self._run_dir = run_dir

    async def which(self, name: str, env: Mapping[str, str]) -> str | None:
        await self._probes.refresh(self.remote, (name,))
        probe = self._probes.cached(self.remote, name)
        return (probe.path or name) if probe is not None and probe.present else None

    async def run(
        self,
        spec: ExecSpec,
        on_line: Callable[[Literal["stdout", "stderr"], str], Awaitable[None]],
        *,
        cancel: asyncio.Event | None,
        on_spawn: Callable[[int], Awaitable[None] | None] | None,
    ) -> ExecOutcome:
        roots = ((spec.tmp, ""), *(((self._run_dir, _REFRACT_DIR),) if self._run_dir is not None else ()))
        files = {_remote_name(root, path, prefix): path.read_bytes()
                 for root, prefix in roots if root.is_dir() for path in sorted(root.rglob("*")) if path.is_file()}
        names = {path: _remote_name(spec.tmp, path) for path in spec.read_back}
        argv = tuple(_rewrite(arg, roots) for arg in spec.argv)

        def launched() -> None:
            # From here a lost connection may leave a CLI that ran. A remote PID means nothing to the local
            # process table, so on_spawn never sees it.
            self.started = True

        async def forward(stream: str, text: str) -> None:
            await on_line("stderr" if stream == "stderr" else "stdout", text)

        control = RunControl(self.attempt_id, argv, self.cwd, spec.env, files, spec.timeout_s)
        try:
            outcome = await run(
                self.remote, control, spec.stdin, forward, cancel=cancel, on_launch=launched,
                reverse_port=self._reverse_port, read_back=tuple(name for name in names.values() if name),
            )
        except RemoteError as exc:
            self.failure = exc
            if self.started:
                # The supervisor kills the tree on channel close; reap confirms it before any next attempt.
                await self._reap()
            raise
        self.tunnel_refused = outcome.tunnel_refused
        back = {path: outcome.read_back[name] for path, name in names.items() if name in outcome.read_back}
        return ExecOutcome(stop_cause=outcome.stop_cause, returncode=outcome.returncode,
                           stderr_tail=outcome.stderr_tail, read_back=back)

    async def _reap(self) -> None:
        try:
            stopped = await reap(self.remote, self.attempt_id)
        except RemoteError as exc:
            stopped = False
            log.warning("Remote attempt reap failed", extra={"event": "remote.reap_failed", "host": self.remote.name,
                                                             "attempt": self.attempt_id, "code": exc.code})
        if not stopped:
            log.warning("Remote attempt not confirmed stopped", extra={
                "event": "remote.reap_unconfirmed", "host": self.remote.name, "attempt": self.attempt_id})


_REFRACT_DIR = "refract"


def _remote_name(root: Path, path: Path, prefix: str = "") -> str:
    try:
        name = path.relative_to(root).as_posix()
    except ValueError:
        return ""
    return name if not prefix else prefix if name == "." else f"{prefix}/{name}"


def _rewrite(arg: str, roots: tuple[tuple[Path, str], ...]) -> str:
    """Point an argument that names a path under a local root at the remote run folder."""
    for root, prefix in roots:
        if name := _remote_name(root, Path(arg), prefix):
            return RUN_DIR_TOKEN if name == "." else f"{RUN_DIR_TOKEN}/{name}"
    return arg


__all__ = ["SshExecutor"]
