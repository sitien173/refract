"""Phase workspaces: build from a checkpoint, remove, and recover.

A workspace lives in `<home>/ws/<12-hex>/` and holds only the files of the phase base checkpoint. The manager writes
only below that directory. The worker installs dependencies itself, so the daemon needs no setup configuration.
"""

from __future__ import annotations

import asyncio
import os
import shutil
import stat
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass, replace
from datetime import UTC, datetime, timedelta
from pathlib import Path

from refract.checkpoints import CheckpointConflict, CheckpointError, materialize
from refract.logging_setup import get_logger
from refract.models import OrchestrationError
from refract.store.database import Database
from refract.store.pool import run_db, run_sync
from refract.store.workspaces import WorkspaceView

log = get_logger("workspaces")

_REMOVE_RETRIES = 4
_REMOVE_DELAY_S = 0.25
_UNSTORED_REASON = "Files above max_file_bytes have no stored content"


def _inside(path: Path, parent: Path) -> bool:
    try:
        return path.resolve().is_relative_to(parent.resolve())
    except OSError:
        return False


def _writable_then_retry(function: Callable[[str], object], path: str, _error: BaseException) -> None:
    """Clear a read-only flag, then retry once; a file that is still locked raises to the caller."""
    os.chmod(path, stat.S_IWRITE | stat.S_IREAD)
    function(path)


@dataclass(frozen=True, slots=True)
class PruneEntry:
    """One workspace that `prune` found, and what it did: `would_remove`, `removed`, `skipped`, or `blocked`."""

    project_root: str
    board: str
    phase: int
    state: str
    root: str
    board_updated_at: str
    outcome: str
    detail: str = ""


def _timestamp(value: str) -> datetime:
    parsed = datetime.fromisoformat(value)
    return parsed if parsed.tzinfo else parsed.replace(tzinfo=UTC)


class WorkspaceManager:
    def __init__(
        self, database: Database, home: Path, *, remove_retries: int = _REMOVE_RETRIES, remove_delay_s: float = _REMOVE_DELAY_S,
    ) -> None:
        self.database = database
        self.home = home
        self.base = home / "ws"
        self.remove_retries = remove_retries
        self.remove_delay_s = remove_delay_s
        self._locks: dict[tuple[str, int], asyncio.Lock] = {}

    # Build

    async def prepare(self, board_id: str, phase: int) -> Path:
        """Return the ready workspace of a board phase, building it first when it is missing or not ready.

        A `ready` workspace keeps its path. A `creating`, `failed`, `removing`, or `removed` one is rebuilt at its
        recorded path. A build failure sets `failed` and raises `OrchestrationError`.
        """
        lock = self._locks.setdefault((board_id, phase), asyncio.Lock())
        async with lock:
            existing = await run_db(self.database.workspace, board_id, phase)
            if existing is not None and existing.state == "ready" and Path(existing.root).is_dir():
                return Path(existing.root)
            return await self._build(board_id, phase, existing)

    async def _build(self, board_id: str, phase: int, existing: WorkspaceView | None) -> Path:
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
        if existing is None:
            root = self.base / uuid.uuid4().hex[:12]
            workspace = await run_db(self.database.create_workspace, board_id, phase, str(root), base.id)
        else:
            root, workspace = Path(existing.root), existing
            # The Coordinator may have captured a new base after a failed build; diffs compare with the row.
            await run_db(self.database.set_workspace_base, workspace.id, base.id)
            await run_db(self.database.set_workspace_state, workspace.id, "creating")
        store = self.home / "checkpoints" / board.project_id
        task = asyncio.ensure_future(
            asyncio.get_running_loop().run_in_executor(None, self._build_files, root, store, base.manifest_sha),
        )
        try:
            await asyncio.shield(task)
        except asyncio.CancelledError:
            await asyncio.gather(task, return_exceptions=True)
            await run_db(self.database.set_workspace_state, workspace.id, "failed")
            raise
        except (CheckpointError, OSError) as exc:
            await run_db(self.database.set_workspace_state, workspace.id, "failed")
            if isinstance(exc, CheckpointConflict) and exc.reason == _UNSTORED_REASON:
                raise OrchestrationError(
                    f"The workspace of phase {phase} could not be built: files above max_file_bytes have no stored "
                    f"content: {', '.join(exc.paths)}.",
                    code="invalid_state",
                    next_action=(
                        "Add the paths to [checkpoint] exclude in .refract/config.toml or raise [checkpoint] "
                        "max_file_bytes, capture a new phase base checkpoint, then submit again."
                    ),
                ) from exc
            raise OrchestrationError(
                f"The workspace of phase {phase} could not be built: {exc}", code="invalid_state",
                next_action="Fix the cause, then submit the job again.",
            ) from exc
        await run_db(self.database.set_workspace_state, workspace.id, "ready")
        return root

    def _build_files(self, root: Path, store: Path, manifest_sha: str) -> None:
        self._rmtree(root)
        materialize(store, manifest_sha, root)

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
        self.database.set_workspace_state(workspace.id, "removed")
        return True

    async def prune(self, older_than_days: int, *, remove: bool, now: datetime | None = None) -> list[PruneEntry]:
        """List each workspace, not removed, whose board has not changed for `older_than_days` days; remove them on request.

        A phase with a queued or running job keeps its workspace. A removal goes through `remove`, so a locked file or
        a root outside the workspace directory leaves the workspace in place and reports `blocked`. The phase lock of
        `prepare` is held while the job check and the removal run, so no build starts in between.
        """
        cutoff = (now or datetime.now(UTC)) - timedelta(days=older_than_days)
        entries: list[PruneEntry] = []
        for workspace in await run_db(self.database.workspaces):
            if workspace.state == "removed":
                continue
            board = await run_db(self.database.board_by_id, workspace.board_id)
            if board is None or _timestamp(board.updated_at) > cutoff:
                continue
            project = await run_db(self.database.project, board.project_id)
            found = PruneEntry(
                project_root="" if project is None else project.root, board=board.slug, phase=workspace.phase,
                state=workspace.state, root=workspace.root, board_updated_at=board.updated_at, outcome="would_remove",
            )
            async with self._locks.setdefault((workspace.board_id, workspace.phase), asyncio.Lock()):
                entries.append(await self._prune_one(workspace, found, remove=remove))
        return entries

    async def _prune_one(self, workspace: WorkspaceView, found: PruneEntry, *, remove: bool) -> PruneEntry:
        if await run_db(self.database.phase_has_active_job, workspace.board_id, workspace.phase):
            return replace(found, outcome="skipped", detail="A queued or running job of this phase needs the workspace.")
        if not remove:
            return found
        if await run_sync(self.remove, workspace.board_id, workspace.phase):
            return replace(found, outcome="removed")
        current = await run_db(self.database.workspace, workspace.board_id, workspace.phase)
        if current is not None and current.state == "removing":
            detail = "A file is locked, so the workspace stays in the removing state. Close the program that holds it and run the command again."
        else:
            detail = "The root is outside the workspace directory, so Refract did not remove it."
        return replace(found, outcome="blocked", detail=detail)

    def recover(self) -> None:
        """At daemon start, fail each `creating` workspace, retry each `removing` removal, and remove the rest of a DONE board."""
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
        for workspace in self.database.workspaces():
            if workspace.state == "removed":
                continue
            board = self.database.board_by_id(workspace.board_id)
            if board is not None and board.status == "DONE":
                self.remove(workspace.board_id, workspace.phase)


__all__ = ["WorkspaceManager"]
