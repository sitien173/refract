"""Handoff, pull, and diff of phase workspaces on a `workspaces` board.

The worker routes, the final handoff of a succeeded worker job, and the Coordinator `checkpoint` tool share these
functions. Each takes the board view, the checkpoint policy of the project, and the database, and reads or writes
only below the Refract home: the checkpoint store, the diff files, and the workspace of the consumer phase.
"""

from __future__ import annotations

import dataclasses
import json
from collections.abc import Collection, Sequence
from pathlib import Path
from typing import Any

from refract.api.mcp.checkpoint_patch import write_patch
from refract.checkpoints import (
    _MANIFEST_VERSION,  # pyright: ignore[reportPrivateUsage]
    CASEFOLD_PATHS,
    Capture,
    ChangedPath,
    CheckpointConflict,
    CheckpointError,
    CheckpointMissing,
    CheckpointPolicy,
    CheckpointTooLarge,
    _write_object_bytes,  # pyright: ignore[reportPrivateUsage]
    capture,
    diff,
    load_manifest,
    pull_paths,
)
from refract.config.models import DaemonConfig
from refract.models import OrchestrationError
from refract.store.board_claims import claim_key
from refract.store.boards import BoardView, CheckpointView, PostView
from refract.store.database import Database
from refract.store.pool import run_db, run_sync
from refract.store.workspaces import WorkspaceView

# Claims compare case-insensitive paths on the platforms whose default file systems ignore case.
CASEFOLD_CLAIMS = CASEFOLD_PATHS
HANDOFF_LABEL = "handoff"
MAX_LISTED_PATHS = 20
_BODY_PATHS = 50


def checkpoint_policy(config: DaemonConfig) -> CheckpointPolicy:
    settings = config.checkpoint
    return CheckpointPolicy(settings.max_bytes, settings.max_file_bytes, tuple(settings.exclude), tuple(settings.patch_exclude))


def checkpoint_store(database: Database, project_id: str) -> Path:
    return database.results_dir.parent / "checkpoints" / project_id


def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def _state(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_state", next_action=next_action)


def listed(paths: Sequence[str]) -> str:
    shown = ", ".join(paths[:MAX_LISTED_PATHS])
    return shown if len(paths) <= MAX_LISTED_PATHS else f"{shown}, and {len(paths) - MAX_LISTED_PATHS} more"


def checkpoint_failure(exc: Exception, op: str) -> OrchestrationError:
    """Map a checkpoint failure of capture, pull, diff, or restore to the error that the caller returns."""
    if isinstance(exc, OrchestrationError):
        return exc
    if isinstance(exc, CheckpointTooLarge):
        largest = ", ".join(f"{path} ({size} bytes)" for path, size in exc.largest)
        return OrchestrationError(
            f"Capture needs {exc.total} bytes, above max_bytes {exc.limit}. Largest: {largest}.",
            code="checkpoint_too_large",
            next_action="Add the large paths to [checkpoint] exclude in <repo>/.refract/config.toml, then capture again.",
        )
    if isinstance(exc, CheckpointConflict):
        return OrchestrationError(
            f"{exc.reason}: {listed(exc.paths)}.", code="invalid_state",
            next_action=(
                "Move or remove the files that block the pull in the workspace, then pull again."
                if op == "pull"
                else "Capture a new checkpoint and pass it as expected, or limit paths to the files to restore."
            ),
        )
    if isinstance(exc, CheckpointMissing):
        return OrchestrationError(str(exc), code="invalid_state", next_action="Capture a new checkpoint.")
    return _invalid(str(exc), "Pass project-relative paths inside the project.")


def _phase(board: BoardView, number: int):
    return next((item for item in board.phases if item.number == number), None)


async def ready_workspace(database: Database, board: BoardView, phase: int) -> WorkspaceView:
    workspace = await run_db(database.workspace, board.id, phase)
    if workspace is None:
        raise _state(
            f"Phase {phase} has no workspace.",
            "Start a job of the phase so that the server builds its workspace, then try again.",
        )
    if workspace.state != "ready" or not Path(workspace.root).is_dir():
        raise _state(
            f"The workspace of phase {phase} is {workspace.state}, not ready.", "Wait until the workspace is ready, then try again.",
        )
    return workspace


def _is_claimed(path: str, keys: Sequence[str]) -> bool:
    key = claim_key(path, casefold=CASEFOLD_CLAIMS)
    return any(key == item or key.startswith(item + "/") for item in keys)


def _claim_keys(claims: Sequence[str]) -> list[str]:
    return [claim_key(item.rstrip("/"), casefold=CASEFOLD_CLAIMS) for item in claims]


async def base_paths_of(database: Database, workspace: WorkspaceView, store: Path) -> Collection[str]:
    """The paths of the base checkpoint that built a workspace; empty when the base is gone."""
    base = await run_db(database.checkpoint, workspace.base_checkpoint)
    return () if base is None else await run_sync(load_manifest, store, base.manifest_sha)


async def capture_workspace(
    database: Database, workspace: WorkspaceView, store: Path, policy: CheckpointPolicy,
) -> Capture:
    """Capture a phase workspace with the file selection of its base.

    A Git checkout lists tracked files under default-excluded directories such as build/. The workspace is not a Git
    root, so the capture walks each such directory of the base too. Without it, an edited base file would look deleted.
    """
    base_paths = await base_paths_of(database, workspace, store)
    # The stat cache is keyed by path only, so each workspace root keeps its own file.
    return await run_sync(
        capture, Path(workspace.root), store, policy,
        cache_name=f"stat-cache-{workspace.id}.json", base_paths=base_paths,
    )


def _claimed_manifest(store: Path, manifest_sha: str, keys: Sequence[str]) -> tuple[str, int, int]:
    """Store a manifest with only the entries under the claims; return its hash, file count, and byte count."""
    entries = load_manifest(store, manifest_sha)
    kept = [entries[path] for path in sorted(entries) if _is_claimed(path, keys)]
    manifest = json.dumps({"version": _MANIFEST_VERSION, "entries": kept}, sort_keys=True, separators=(",", ":"))
    return _write_object_bytes(store, manifest.encode("utf-8")), len(kept), sum(int(item["size"]) for item in kept)


@dataclasses.dataclass(frozen=True)
class HandoffResult:
    checkpoint: CheckpointView
    post: PostView
    outside_claims: tuple[str, ...]


def _handoff_body(checkpoint: CheckpointView, claims: Sequence[str], outside: Sequence[str]) -> str:
    lines = [
        f"Handoff of phase {checkpoint.phase}: checkpoint {checkpoint.id}, {checkpoint.files} files, {checkpoint.bytes} bytes.",
        f"Claimed paths: {listed(list(claims)) or 'none'}.",
    ]
    if outside:
        shown = list(outside[:_BODY_PATHS])
        extra = len(outside) - len(shown)
        lines.append(f"Changed outside the claims, not in the handoff: {', '.join(shown)}{f', and {extra} more' if extra else ''}.")
    return "\n".join(lines)


async def handoff(
    database: Database, board: BoardView, phase: int, policy: CheckpointPolicy, *, job_id: str,
) -> HandoffResult:
    """Capture the claimed paths of the phase workspace as a `handoff` checkpoint and write the `handoff` post.

    The checkpoint holds only the paths under the claims of the phase, and the row keeps those claims as its scope, so a
    pull or a diff still works after the phase releases its claims. The post mentions each phase that
    depends on this one and `role:coordinator`, and lists the changed paths outside the claims.
    """
    workspace = await ready_workspace(database, board, phase)
    project = await run_db(database.project, board.project_id)
    if project is None:
        raise _state("The project of the board was removed.", "Register the project again.")
    store = checkpoint_store(database, board.project_id)
    claims = board.claims.get(phase, ())
    try:
        full_sha = (await capture_workspace(database, workspace, store, policy)).manifest_sha
        sha, files, size = await run_sync(_claimed_manifest, store, full_sha, _claim_keys(claims))
        outside = await _outside_claims(database, store, workspace, full_sha, claims, policy)
    except CheckpointError as exc:
        raise checkpoint_failure(exc, "capture") from exc
    row = await run_db(
        database.add_checkpoint, board.id, phase=phase, label=HANDOFF_LABEL, manifest_sha=sha, files=files, bytes_=size,
        source="workspace", paths=list(claims),
    )
    mentions = [f"phase:{item.number}" for item in board.phases if phase in item.depends_on] + ["role:coordinator"]
    post = await run_db(
        database.add_post, board.id, phase=phase, author_kind="job", author_job_id=job_id, kind="handoff",
        body=_handoff_body(row, claims, outside), mentions=mentions,
    )
    return HandoffResult(row, post, tuple(outside))


async def _outside_claims(
    database: Database, store: Path, workspace: WorkspaceView, full_sha: str, claims: Sequence[str], policy: CheckpointPolicy,
) -> list[str]:
    base = await run_db(database.checkpoint, workspace.base_checkpoint)
    if base is None:
        return []
    keys = _claim_keys(claims)
    result = await run_sync(diff, store, base.manifest_sha, full_sha, None, policy.patch_exclude)
    return [item.path for item in result.changed if not _is_claimed(item.path, keys)]


async def latest_handoff(database: Database, board: BoardView, phase: int, *, worker: bool = False) -> CheckpointView:
    rows = [
        item for item in await run_db(database.checkpoints, board.id) if item.phase == phase and item.label == HANDOFF_LABEL
    ]
    if not rows:
        if worker:
            raise _state(
                f"Phase {phase} has no handoff checkpoint yet; do the tasks that do not need it, then end with NEXT: WAITING phase:{phase}.",
                f"End with NEXT: WAITING phase:{phase}; the Coordinator resumes the job after phase {phase} publishes a handoff.",
            )
        raise _state(
            f"Phase {phase} has no handoff checkpoint.", f"Wait until phase {phase} publishes a handoff, then pull again.",
        )
    return rows[-1]


def handoff_scope(source: CheckpointView, phase: int) -> tuple[str, ...]:
    """The paths that a handoff covers; refuse a handoff that has no recorded scope."""
    if source.paths is None:
        raise _state(
            f"The handoff of phase {phase} has no recorded path scope, so Refract cannot tell which paths it covers.",
            f"Capture a new handoff of phase {phase} (a job of the phase, or checkpoint op=capture source=workspace "
            f"label=handoff), then try again.",
        )
    return source.paths


@dataclasses.dataclass(frozen=True)
class PullResult:
    checkpoint: str
    written: list[str]


async def pull(
    database: Database, board: BoardView, phase: int, from_phase: int, policy: CheckpointPolicy, *, worker: bool = False,
) -> PullResult:
    """Write the paths of the latest handoff of a dependency into the workspace of `phase`, and record the pull.

    The paths are the scope stored with the handoff, not the claims of the producer now, which the producer may have released.
    """
    consumer = _phase(board, phase)
    if consumer is None:
        raise _invalid(f"Phase {phase} does not exist on board {board.slug!r}.", "Pass a phase number from board_read.")
    if _phase(board, from_phase) is None:
        raise _invalid(f"Phase {from_phase} does not exist on board {board.slug!r}.", "Pass a phase number from board_read.")
    if from_phase not in consumer.depends_on:
        raise _invalid(
            f"Phase {from_phase} is not a dependency of phase {phase}.",
            f"Pull only from a phase in depends_on of phase {phase}: {list(consumer.depends_on)}.",
        )
    workspace = await ready_workspace(database, board, phase)
    source = await latest_handoff(database, board, from_phase, worker=worker)
    scope = handoff_scope(source, from_phase)
    if not scope:
        # A handoff of a phase with no claims holds no files, so nothing is pulled and no pull is recorded.
        return PullResult(source.id, [])
    store = checkpoint_store(database, board.project_id)
    try:
        # The consumer base lists the tracked files under default-excluded directories, which a pull then keeps in view.
        written = await run_sync(
            pull_paths, store, Path(workspace.root), source.manifest_sha, scope, exclude=policy.exclude,
            casefold=CASEFOLD_CLAIMS, base_paths=await base_paths_of(database, workspace, store),
        )
    except (CheckpointError, ValueError) as exc:
        raise checkpoint_failure(exc, "pull") from exc
    await run_db(database.add_pull, board.id, phase, from_phase, source.id)
    return PullResult(source.id, written)


@dataclasses.dataclass(frozen=True)
class DiffOutcome:
    patch_path: Path
    changed: tuple[ChangedPath, ...]


async def diff_phase(
    database: Database, board: BoardView, phase: int, of_phase: int | None, policy: CheckpointPolicy,
) -> DiffOutcome:
    """Write the patch from a phase base to the current workspace of `phase`, or to the latest handoff of `of_phase`."""
    store = checkpoint_store(database, board.project_id)
    scope: tuple[str, ...] | None = None
    try:
        if of_phase is None:
            workspace = await ready_workspace(database, board, phase)
            base_id = workspace.base_checkpoint
            target_sha = (await capture_workspace(database, workspace, store, policy)).manifest_sha
        else:
            view = _phase(board, of_phase)
            if view is None:
                raise _invalid(f"Phase {of_phase} does not exist on board {board.slug!r}.", "Pass a phase number from board_read.")
            base_id = view.base_checkpoint
            handoff_row = await latest_handoff(database, board, of_phase)
            target_sha = handoff_row.manifest_sha
            scope = handoff_scope(handoff_row, of_phase)
        base = await run_db(database.checkpoint, base_id) if base_id else None
        if base is None or base.board_id != board.id:
            raise _state(
                f"Phase {of_phase or phase} has no base checkpoint to compare with.",
                "Ask the Coordinator to set base_checkpoint of the phase.",
            )
        # A handoff holds only the paths of its stored scope, so the patch of a handoff covers only those.
        result = await run_sync(
            diff, store, base.manifest_sha, target_sha, None if scope is None else list(scope), policy.patch_exclude,
            casefold=CASEFOLD_CLAIMS,
        )
    except (CheckpointError, ValueError) as exc:
        raise checkpoint_failure(exc, "diff") from exc
    path = await run_sync(write_patch, database.results_dir.parent / "diffs", result.patch)
    return DiffOutcome(path, result.changed)


def changed_payload(changed: Sequence[ChangedPath]) -> list[dict[str, Any]]:
    return [{"path": item.path, "status": item.status, "binary": item.binary} for item in changed]
