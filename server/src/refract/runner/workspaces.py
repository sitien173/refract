"""Phase workspaces: build from a checkpoint, copy configured paths, run setup commands, remove, and recover.

A workspace lives in `<home>/ws/<12-hex>/` and its setup log in `<home>/ws/<12-hex>.setup.log`, so the log never
enters a capture of the workspace. The manager writes only below that directory and reads the checkout.
"""

from __future__ import annotations

import asyncio
import os
import shutil
import stat
import subprocess
import threading
import time
import uuid
from collections.abc import Callable, Sequence
from pathlib import Path

from refract.checkpoints import CheckpointError, materialize
from refract.config.workspace_setup import WorkspaceSetup
from refract.logging_setup import get_logger
from refract.models import OrchestrationError
from refract.runner.processes import kill_process_tree, prepare_command, process_group_kwargs
from refract.store.database import Database
from refract.store.pool import run_db, run_sync
from refract.store.workspaces import WorkspaceView

log = get_logger("workspaces")

_POLL_S = 0.1
_REMOVE_RETRIES = 4
_REMOVE_DELAY_S = 0.25


class WorkspaceSetupError(Exception):
    """A setup command failed, timed out, or could not start. `exit_code` is None when it never exited."""

    def __init__(self, command: Sequence[str], exit_code: int | None, log_path: Path, reason: str = "failed") -> None:
        self.command = tuple(command)
        self.exit_code = exit_code
        self.log_path = log_path
        code = "no exit code" if exit_code is None else f"exit code {exit_code}"
        super().__init__(f"Workspace setup command {' '.join(self.command)} {reason} ({code}). Log: {log_path}.")


class _Aborted(Exception):
    """The job was cancelled while the workspace was building."""


class _Abort:
    """Set when the build task is cancelled or when the cancel event of the job is set."""

    def __init__(self, cancel: threading.Event | None) -> None:
        self._own = threading.Event()
        self._cancel = cancel

    def set(self) -> None:
        self._own.set()

    def is_set(self) -> bool:
        return self._own.is_set() or (self._cancel is not None and self._cancel.is_set())


def _same_root(left: str, right: Path) -> bool:
    def norm(value: str | Path) -> str:
        return os.path.normcase(os.path.normpath(Path(value).expanduser().resolve()))

    return norm(left) == norm(right)


def _inside(path: Path, parent: Path) -> bool:
    try:
        return path.resolve().is_relative_to(parent.resolve())
    except OSError:
        return False


def _is_link(path: Path) -> bool:
    return path.is_symlink() or os.path.isjunction(path)


def _remove_link(path: Path) -> None:
    """Remove a symlink or a junction itself, never the directory that it points to."""
    try:
        os.unlink(path)
    except OSError:
        os.rmdir(path)


def _linked_parent(root: Path, target: Path) -> Path | None:
    """The first directory between root and target that is a symlink or a junction."""
    current = root
    for part in target.relative_to(root).parts[:-1]:
        current = current / part
        if _is_link(current):
            return current
    return None


def _clear_links(source: Path, target: Path) -> None:
    """Remove each symlink or junction in the workspace at a path that the copy of source writes."""
    if _is_link(target):
        _remove_link(target)
        return
    if source.is_symlink() or not source.is_dir() or not target.is_dir():
        return
    for directory, dirnames, filenames in os.walk(source):
        relative = Path(directory).relative_to(source)
        for name in [*dirnames, *filenames]:
            dest = target / relative / name
            if _is_link(dest):
                _remove_link(dest)


def _writable_then_retry(function: Callable[[str], object], path: str, _error: BaseException) -> None:
    """Clear a read-only flag, then retry once; a file that is still locked raises to the caller."""
    os.chmod(path, stat.S_IWRITE | stat.S_IREAD)
    function(path)


class WorkspaceManager:
    def __init__(
        self, database: Database, home: Path, setup_for: Callable[[Path], Sequence[WorkspaceSetup]],
        *, remove_retries: int = _REMOVE_RETRIES, remove_delay_s: float = _REMOVE_DELAY_S,
    ) -> None:
        self.database = database
        self.home = home
        self.base = home / "ws"
        self.setup_for = setup_for
        self.remove_retries = remove_retries
        self.remove_delay_s = remove_delay_s
        self._locks: dict[tuple[str, int], asyncio.Lock] = {}

    # Build

    async def prepare(
        self, board_id: str, phase: int, project_root: Path, cancel: threading.Event | None = None,
    ) -> Path:
        """Return the ready workspace of a board phase, building it first when it is missing or not ready.

        A `ready` workspace keeps its path. A `creating`, `failed`, `removing`, or `removed` one is rebuilt at its
        recorded path. A setup failure sets `failed` and raises `WorkspaceSetupError`. When cancel is set during the
        build, the running setup command stops, the workspace becomes `failed`, and `OrchestrationError` is raised.
        """
        lock = self._locks.setdefault((board_id, phase), asyncio.Lock())
        async with lock:
            existing = await run_db(self.database.workspace, board_id, phase)
            if existing is not None and existing.state == "ready" and Path(existing.root).is_dir():
                return Path(existing.root)
            return await self._build(board_id, phase, project_root, existing, cancel)

    async def _build(
        self, board_id: str, phase: int, project_root: Path, existing: WorkspaceView | None,
        cancel: threading.Event | None,
    ) -> Path:
        board = await run_db(self.database.board_by_id, board_id)
        view = None if board is None else next((item for item in board.phases if item.number == phase), None)
        if board is None or view is None or not view.base_checkpoint:
            raise OrchestrationError(
                f"Phase {phase} has no base_checkpoint, so it has no workspace.", code="invalid_request",
                next_action="Capture a checkpoint and set base_checkpoint of the phase with board_write op=phase.",
            )
        base = await run_db(self.database.checkpoint, view.base_checkpoint)
        if base is None or base.board_id != board_id:
            raise OrchestrationError(
                f"The base_checkpoint of phase {phase} is not a checkpoint of this board.", code="invalid_request",
                next_action="Set base_checkpoint of the phase to a checkpoint ID from board_read.",
            )
        setups = await run_sync(self.setup_for, project_root)
        setup = next((item for item in setups if _same_root(item.root, project_root)), None)
        if existing is None:
            root = self.base / uuid.uuid4().hex[:12]
            workspace = await run_db(self.database.create_workspace, board_id, phase, str(root), base.id)
        else:
            root, workspace = Path(existing.root), existing
            await run_db(self.database.set_workspace_state, workspace.id, "creating")
        store = self.home / "checkpoints" / board.project_id
        abort = _Abort(cancel)
        task = asyncio.ensure_future(
            asyncio.get_running_loop().run_in_executor(
                None, self._build_files, root, store, base.manifest_sha, project_root, setup, abort,
            ),
        )
        try:
            await asyncio.shield(task)
        except asyncio.CancelledError:
            abort.set()
            await asyncio.gather(task, return_exceptions=True)
            await run_db(self.database.set_workspace_state, workspace.id, "failed")
            raise
        except _Aborted:
            await run_db(self.database.set_workspace_state, workspace.id, "failed")
            raise OrchestrationError(
                f"The workspace build of phase {phase} was cancelled.", code="invalid_state",
                next_action="Submit the job again to build the workspace.",
            ) from None
        except (WorkspaceSetupError, CheckpointError, OSError) as exc:
            await run_db(self.database.set_workspace_state, workspace.id, "failed")
            if isinstance(exc, WorkspaceSetupError):
                raise
            raise OrchestrationError(
                f"The workspace of phase {phase} could not be built: {exc}", code="invalid_state",
                next_action="Fix the cause, then submit the job again.",
            ) from exc
        await run_db(self.database.set_workspace_state, workspace.id, "ready")
        return root

    def _build_files(
        self, root: Path, store: Path, manifest_sha: str, project_root: Path, setup: WorkspaceSetup | None,
        abort: _Abort,
    ) -> None:
        self._rmtree(root)
        materialize(store, manifest_sha, root)
        if setup is None:
            return
        self._copy(project_root, root, setup.copy)
        log_path = root.with_name(f"{root.name}.setup.log")
        with log_path.open("wb") as sink:
            for command in setup.commands:
                if abort.is_set():
                    raise _Aborted
                self._run(root, command.cwd, command.argv, setup.timeout_s, sink, log_path, abort)

    @staticmethod
    def _copy(project_root: Path, root: Path, paths: Sequence[str]) -> None:
        """Copy each existing path from the checkout into the workspace; a missing path is skipped.

        The copy never writes through a link in the workspace. A path under a linked directory is refused, and a symlink
        or junction where the copy writes is removed first, so a link from the base checkpoint cannot lead outside.
        """
        for relative in paths:
            source, target = project_root / relative, root / relative
            if not os.path.lexists(source):
                log.info("Workspace copy path is missing", extra={"event": "workspace.copy_missing", "path": relative})
                continue
            linked = _linked_parent(root, target)
            if linked is not None:
                raise OSError(f"Copy path {relative} is under a symlink or junction: {linked.relative_to(root).as_posix()}")
            if not _inside(source, project_root) or not _inside(target.parent, root):
                raise OSError(f"Copy path {relative} leaves the project")
            target.parent.mkdir(parents=True, exist_ok=True)
            _clear_links(source, target)
            if source.is_dir() and not source.is_symlink():
                shutil.copytree(source, target, symlinks=True, dirs_exist_ok=True)
            else:
                shutil.copy2(source, target, follow_symlinks=False)

    @staticmethod
    def _run(
        root: Path, cwd: str, argv: Sequence[str], timeout_s: int, sink, log_path: Path, abort: _Abort,
    ) -> None:
        """Run one setup argv with `shell=False` in a project-relative directory; output goes to the log."""
        work = root / cwd
        sink.write(f"$ {' '.join(argv)}\n".encode())
        sink.flush()
        found = shutil.which(argv[0])
        if found is None and ("/" in argv[0] or os.sep in argv[0]) and (work / argv[0]).exists():
            found = str(work / argv[0])
        if found is None or not _inside(work, root) or not work.is_dir():
            reason = "was not found" if found is None else "has a working directory outside the workspace"
            sink.write(f"{reason}\n".encode())
            raise WorkspaceSetupError(argv, None, log_path, reason)
        try:
            process = subprocess.Popen(
                prepare_command([found, *argv[1:]]), cwd=work, stdin=subprocess.DEVNULL, stdout=sink,
                stderr=subprocess.STDOUT, shell=False, **process_group_kwargs(),
            )
        except OSError as exc:
            sink.write(f"could not start: {exc}\n".encode())
            raise WorkspaceSetupError(argv, None, log_path, f"could not start: {exc}") from exc
        deadline = time.monotonic() + timeout_s
        while process.poll() is None:
            if abort.is_set() or time.monotonic() >= deadline:
                kill_process_tree(process.pid)
                process.wait()
                if abort.is_set():
                    raise _Aborted
                sink.write(f"timed out after {timeout_s}s\n".encode())
                raise WorkspaceSetupError(argv, None, log_path, f"timed out after {timeout_s}s")
            time.sleep(_POLL_S)
        if process.returncode != 0:
            raise WorkspaceSetupError(argv, process.returncode, log_path)

    # Remove and recover

    def _rmtree(self, path: Path) -> None:
        """Delete a directory tree, retrying while a file is locked; raise the last OSError when it stays locked."""
        for attempt in range(self.remove_retries + 1):
            try:
                if os.path.lexists(path):
                    shutil.rmtree(path, onexc=_writable_then_retry)
                return
            except OSError:
                if attempt == self.remove_retries:
                    raise
                time.sleep(self.remove_delay_s * (attempt + 1))

    def remove(self, board_id: str, phase: int) -> bool:
        """Delete the workspace directory and set `removed`; a locked file leaves it `removing` and returns False."""
        workspace = self.database.workspace(board_id, phase)
        if workspace is None or workspace.state == "removed":
            return True
        root = Path(workspace.root)
        if not _inside(root, self.base) or root.resolve() == self.base.resolve():
            log.warning("Workspace root is outside the workspace directory", extra={"event": "workspace.root_refused"})
            return False
        self.database.set_workspace_state(workspace.id, "removing")
        try:
            self._rmtree(root)
        except OSError:
            log.warning("Workspace removal is blocked", extra={"event": "workspace.removal_blocked", "root": str(root)}, exc_info=True)
            return False
        root.with_name(f"{root.name}.setup.log").unlink(missing_ok=True)
        self.database.set_workspace_state(workspace.id, "removed")
        return True

    def recover(self) -> None:
        """At daemon start, delete each `creating` workspace and set it `failed`, and retry each `removing` removal."""
        for workspace in self.database.workspaces("creating"):
            root = Path(workspace.root)
            try:
                if _inside(root, self.base) and root.resolve() != self.base.resolve():
                    self._rmtree(root)
            except OSError:
                log.warning("Unfinished workspace is locked", extra={"event": "workspace.recover_locked", "root": str(root)}, exc_info=True)
            self.database.set_workspace_state(workspace.id, "failed")
        for workspace in self.database.workspaces("removing"):
            self.remove(workspace.board_id, workspace.phase)


__all__ = ["WorkspaceManager", "WorkspaceSetupError"]
