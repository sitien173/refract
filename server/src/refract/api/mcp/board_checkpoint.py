"""Coordinator checkpoint tool: capture, diff, restore, and pull for plan boards."""

from __future__ import annotations

from pathlib import Path
from typing import Annotated, Literal

from mcp.server.mcpserver import Context
from pydantic import Field

from refract.api.mcp import board as board_tools
from refract.api.mcp.board import CASEFOLD_CLAIMS, _board, _fit, _invalid, _spill_dir
from refract.api.mcp.checkpoint_patch import write_patch
from refract.api.mcp.responses import _render_payload
from refract.api.mcp.tools import _annotations, _logged_request, _runtime, _tool
from refract.board_handoffs import capture_workspace, checkpoint_failure, pull, ready_workspace
from refract.checkpoints import (
    CheckpointConflict,
    CheckpointMissing,
    CheckpointTooLarge,
    capture,
    diff,
    restore,
)
from refract.models import OrchestrationError
from refract.runtime import Runtime
from refract.store.boards import BoardView, CheckpointView, claim_key
from refract.store.pool import run_db, run_sync

CheckpointOp = Literal["capture", "diff", "restore", "pull"]
CheckpointSource = Literal["checkout", "workspace"]
_DIFF_NOTE = "Paths that the checkpoint excludes, such as secrets and [checkpoint] exclude globs, do not appear."
_CHECKPOINT_DESCRIPTION = (
    "Capture, diff, restore, or pull project files for a plan board. op=capture stores a snapshot with label and phase and "
    "returns {checkpoint}; source=workspace captures the workspace of phase instead of the checkout. op=diff compares checkpoint IDs base and target, writes a patch file, and returns "
    "{changed, unclaimed, patch_path, note}; each changed path names the phase whose claim covers it, or null. "
    "A changed path that matches [checkpoint] patch_exclude has patch_excluded true and one line, no text, in the patch. "
    "op=restore makes the paths match checkpoint target in the checkout, refuses unless they match checkpoint expected "
    "now or while a checkout job is queued or running, and returns {pre_restore, written}. A job in a workspace does not "
    "block a restore. paths limits diff and restore. op=pull takes phase, the consumer, and from_phase, a dependency of "
    "phase. It writes the claimed paths of from_phase from its latest handoff checkpoint into the workspace of phase, "
    "deletes the paths that the handoff removed, records the pull, and returns {pull, written}."
)


def _home(runtime: Runtime) -> Path:
    return runtime.database.results_dir.parent


async def _checkpoint_row(runtime: Runtime, board: BoardView, checkpoint_id: str, label: str) -> CheckpointView:
    row = await run_db(runtime.database.checkpoint, checkpoint_id) if checkpoint_id else None
    if row is None or row.board_id != board.id:
        raise _invalid(f"{label} is not a checkpoint of board {board.slug!r}.", "Pass a checkpoint ID from board_read.")
    return row


async def _pull(
    runtime: Runtime, board: BoardView, project_root: Path, phase: int | None, from_phase: int | None,
) -> str:
    if phase is None or from_phase is None:
        raise _invalid("op=pull needs phase and from_phase.", "Pass phase, the consumer, and from_phase, the producer.")
    policy = await board_tools._policy(runtime, project_root)
    result = await pull(runtime.database, board, phase, from_phase, policy)
    payload = {
        "pull": {"phase": phase, "from_phase": from_phase, "checkpoint": result.checkpoint},
        "written": result.written, "truncated": False, "result_path": None,
    }
    return _fit(payload, ("written",), _spill_dir(runtime), f"pull-{result.checkpoint}")


def _claim_phase(path: str, claims: dict[int, tuple[str, ...]]) -> int | None:
    key = claim_key(path, casefold=CASEFOLD_CLAIMS)
    for phase, paths in sorted(claims.items()):
        for claimed in paths:
            claimed_key = claim_key(claimed, casefold=CASEFOLD_CLAIMS)
            if key == claimed_key or key.startswith(claimed_key + "/"):
                return phase
    return None


@_tool(
    title="Checkpoint Project Files",
    description=_CHECKPOINT_DESCRIPTION,
    annotations=_annotations("Checkpoint Project Files", read_only=False, destructive=True, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("checkpoint")
async def checkpoint(
    path: Annotated[str, Field(description=board_tools._PATH_DESCRIPTION, min_length=1)],
    slug: Annotated[str, Field(description="Plan slug.", min_length=1)],
    op: Annotated[CheckpointOp, Field(description="capture, diff, restore, or pull.")],
    ctx: Context,
    phase: Annotated[
        int | None,
        Field(description="Phase number of a capture or a restore; empty for the whole plan. op=capture with source=workspace and op=pull need it.", ge=1),
    ] = None,
    label: Annotated[str, Field(description="Capture label, such as base, candidate, or accepted.", max_length=64)] = "",
    base: Annotated[str, Field(description="op=diff: the older checkpoint ID.")] = "",
    target: Annotated[str, Field(description="op=diff: the newer checkpoint ID. op=restore: the checkpoint to restore.")] = "",
    expected: Annotated[str, Field(description="op=restore: the checkpoint that the paths must match now.")] = "",
    paths: Annotated[
        tuple[str, ...], Field(description="Project-relative files or directories that limit diff and restore.", max_length=256),
    ] = (),
    source: Annotated[
        CheckpointSource, Field(description="op=capture: capture the checkout, or the workspace of phase."),
    ] = "checkout",
    from_phase: Annotated[
        int | None, Field(description="op=pull: the producer phase, which must be a dependency of phase.", ge=1),
    ] = None,
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    board = await _board(runtime, project.id, slug)
    if phase is not None and all(item.number != phase for item in board.phases):
        raise _invalid(f"Phase {phase} does not exist on board {slug!r}.", "Pass a phase number from board_read.")
    if source != "checkout" and op != "capture":
        raise _invalid(f"source={source} applies only to op=capture.", "Remove source, or use op=capture.")
    root = Path(project.root)
    store = _home(runtime) / "checkpoints" / project.id
    selected = list(paths) or None
    try:
        if op == "pull":
            return await _pull(runtime, board, root, phase, from_phase)
        if op == "capture":
            if not label.strip():
                raise _invalid("op=capture needs a label.", "Pass a label such as base, candidate, or accepted.")
            workspace = None
            if source == "workspace":
                if phase is None:
                    raise _invalid("source=workspace needs phase.", "Pass the phase whose workspace to capture.")
                workspace = await ready_workspace(runtime.database, board, phase)
            policy = await board_tools._policy(runtime, root)
            if workspace is None:
                captured = await run_sync(capture, root, store, policy)
            else:
                captured = await capture_workspace(runtime.database, workspace, store, policy)
            row = await run_db(
                runtime.database.add_checkpoint, board.id, phase=phase, label=label.strip(),
                manifest_sha=captured.manifest_sha, files=captured.files, bytes_=captured.bytes, source=source,
                # A workspace capture of a phase covers the claims that the phase holds now, which a later pull keeps.
                paths=list(board.claims.get(phase or 0, ())) if workspace is not None else None,
            )
            return _render_payload({"checkpoint": {
                "id": row.id, "label": row.label, "phase": row.phase, "files": row.files, "bytes": row.bytes,
                "excluded": captured.excluded,
            }})
        if op == "diff":
            older = await _checkpoint_row(runtime, board, base, "base")
            newer = await _checkpoint_row(runtime, board, target, "target")
            policy = await board_tools._policy(runtime, root)
            result = await run_sync(diff, store, older.manifest_sha, newer.manifest_sha, selected, policy.patch_exclude)
            patch_path = await run_sync(write_patch, _home(runtime) / "diffs", result.patch)
            changed = [
                {
                    "path": item.path, "status": item.status, "binary": item.binary,
                    "phase": _claim_phase(item.path, board.claims), **({"patch_excluded": True} if item.patch_excluded else {}),
                }
                for item in result.changed
            ]
            left_out = sum(item.patch_excluded for item in result.changed)
            payload = {
                "changed": changed,
                "unclaimed": [item["path"] for item in changed if item["phase"] is None],
                "patch_path": str(patch_path),
                "note": f"{_DIFF_NOTE} {left_out} changed paths match [checkpoint] patch_exclude; the patch has one line and no text for each.",
                "truncated": False,
                "result_path": None,
            }
            return _fit(payload, ("changed", "unclaimed"), _spill_dir(runtime), f"diff-{patch_path.stem}")
        wanted = await _checkpoint_row(runtime, board, target, "target")
        current = await _checkpoint_row(runtime, board, expected, "expected")
        policy = await board_tools._policy(runtime, root)
        before, written = await run_sync(
            runtime.restore_checkpoint, project.id,
            lambda: restore(
                root, store, policy, target_sha=wanted.manifest_sha, expected_sha=current.manifest_sha, paths=selected,
            ),
        )
    except (CheckpointTooLarge, CheckpointConflict, CheckpointMissing, ValueError) as exc:
        if isinstance(exc, OrchestrationError):
            raise
        raise checkpoint_failure(exc, op) from exc
    row = await run_db(
        runtime.database.add_checkpoint, board.id, phase=phase, label="pre-restore",
        manifest_sha=before.manifest_sha, files=before.files, bytes_=before.bytes,
    )
    payload = {"pre_restore": row.id, "written": written, "truncated": False, "result_path": None}
    return _fit(payload, ("written",), _spill_dir(runtime), f"restore-{row.id}")
