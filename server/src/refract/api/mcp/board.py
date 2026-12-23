"""Coordinator board tools: board_read, board_write, and board_post."""

from __future__ import annotations

import dataclasses
import hashlib
from pathlib import Path
from typing import Annotated, Any, Literal

from mcp.server.mcpserver import Context
from pydantic import Field

from refract.api.mcp.responses import (
    ENVELOPE_MARGIN_BYTES,
    _fits_response,
    _json,
    _render_payload,
    materialize_result,
)
from refract.api.mcp.tools import _annotations, _logged_request, _runtime, _tool
from refract.board_handoffs import CASEFOLD_CLAIMS, checkpoint_policy
from refract.checkpoints import CheckpointPolicy
from refract.logging_setup import redact_text
from refract.models import OrchestrationError
from refract.runner.submission import plan_error
from refract.runtime import Runtime
from refract.store.boards import MAX_POST_BYTES, BoardView, PostKind
from refract.store.journal import post_header
from refract.store.pool import run_db, run_sync

MAX_READ_LIMIT = 200
MAX_POST_IDS = 20
WriteOp = Literal["create", "state", "phase", "claims", "release", "debt_add", "debt_remove"]
ReadView = Literal["", "journal"]
_PATH_DESCRIPTION = "Absolute or home-relative project directory; inside Git, Refract uses the Git root."
_WRITE_KEYS: dict[str, frozenset[str]] = {
    "create": frozenset({"phases"}),
    "state": frozenset({"status", "state"}),
    "claims": frozenset({"claims"}),
    "release": frozenset({"phase"}),
    "debt_add": frozenset({"phase", "item", "owner"}),
    "debt_remove": frozenset({"id"}),
}
# Rows hold these now; `op=state` cannot write them into the state object.
_ROW_STATE_KEYS = ("debt", "completed_phases")

_READ_DESCRIPTION = (
    "Read the plan boards of the project that contains path. Without slug, returns {boards}. With slug, returns "
    "{board, checkpoints, workspaces, stale_pulls, debt, posts, next_after, truncated, result_path}: the board state, "
    "phases, claims, and debt rows, and up to limit post headers with an ID above after. workspaces lists {phase, state, "
    "root, base_checkpoint} of each phase workspace. stale_pulls lists {consumer_phase, producer_phase, pulled_checkpoint, "
    "latest_handoff} for each pull that a newer handoff of the producer made stale. A header has id, phase, kind, author_kind, "
    "author_job_id, mentions, created_at, size_bytes, and first_line, and no body. phase limits the phases, claims, "
    "checkpoints, debt, and posts to one phase. post_ids lists at most 20 post IDs and returns {posts, truncated, "
    "result_path} with the full body of each; it ignores phase, after, and limit. view=journal with phase returns "
    "{phase, jobs, posts, truncated, result_path}: the phase row, the jobs of the phase, and the phase post headers. "
    "If truncated is true, read the full page at result_path, a .json file. Read the next page with after=next_after."
)
_WRITE_DESCRIPTION = (
    "Change a plan board. op=create takes data {phases: [{number, title, files, depends_on}]} and ignores "
    "expected_revision. op=state takes data {status, state}. op=phase takes data {number} plus the phase fields "
    "to set: title, status, files, depends_on, base_checkpoint, impl_checkpoint, impl_job, review_job, summary, "
    "spec_status, and quality_status, which take PASS, PASS_WITH_DEBT, FAIL, or null. Complete a phase with op=phase, "
    "status=done, and summary; status=done also removes the workspace of the phase. op=claims takes data {claims: {\"<phase>\": [paths]}} and replaces the claims of each "
    "listed phase. op=release takes data {phase}. op=debt_add takes data {phase, item, owner} and op=debt_remove takes "
    "data {id}; board_read lists the debt rows. op=state rejects the keys debt and completed_phases. Every other op "
    "needs expected_revision from board_read; a stale revision returns invalid_state. Returns {board}."
)
_POST_DESCRIPTION = (
    "Append a Coordinator post to a plan board. kind is prompt, note, journal, review, message, decision, or result. "
    "The server writes question and answer posts. mentions lists phase:<N>, job:<id>, role:<name>, or all. body is at most 65536 UTF-8 bytes. Returns {post}."
)


SERVER_POST_KINDS = frozenset({"question", "answer", "handoff"})


def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def server_kind_error(kind: str) -> OrchestrationError:
    """The refusal of a post kind that only the server writes."""
    if kind == "handoff":
        return _invalid(
            "The server writes handoff posts.",
            "A worker writes one with `refract board handoff`; read the handoff posts with board_read.",
        )
    return _invalid(f"The server writes {kind} posts.", "Answer with the answer tool; do not post question or answer.")


def _spill_dir(runtime: Runtime) -> Path:
    return runtime.database.results_dir.parent / "boards"


def _fits(payload: dict[str, Any]) -> bool:
    return _fits_response(_json(payload), margin=ENVELOPE_MARGIN_BYTES)


def _fit(payload: dict[str, Any], items_keys: tuple[str, ...], spill_dir: Path, prefix: str) -> str:
    """Return `payload` when it fits; else write it whole to result_path and cut post bodies, then trailing items."""
    text = _json(payload)
    if _fits(payload):
        return text
    name = f"{prefix}-{hashlib.sha256(text.encode('utf-8')).hexdigest()[:16]}"
    fitted = {**payload, "truncated": True, "result_path": str(materialize_result(spill_dir, name, text, ".json"))}
    for items_key in items_keys:
        items = [
            {key: value for key, value in item.items() if key != "body"} if isinstance(item, dict) else item
            for item in payload[items_key]
        ]
        fitted[items_key] = items
        while items and not _fits(fitted):
            items.pop()
    if not _fits(fitted) and "board" in fitted:
        fitted["board"] = _board_summary_from(fitted["board"])
        for key in ("checkpoints", "workspaces", "stale_pulls"):
            fitted[key] = []
    return _render_payload(fitted)


def _board_summary_from(board: dict[str, Any]) -> dict[str, Any]:
    return {key: board[key] for key in ("id", "slug", "status", "revision")}


def _summary(board: BoardView) -> dict[str, Any]:
    return {
        "id": board.id, "slug": board.slug, "status": board.status, "revision": board.revision,
        "current_phase": board.state.get("current_phase"), "updated_at": board.updated_at,
    }


async def _board(runtime: Runtime, project_id: str, slug: str) -> BoardView:
    board = await run_db(runtime.database.board, project_id, slug)
    if board is None:
        raise _invalid(
            f"Board {slug!r} does not exist in this project.",
            "List the boards with board_read and no slug, or create the board with board_write op=create.",
        )
    return board


def _phase_number(value: Any, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value < 1:
        raise _invalid(f"{label} must be a phase number from 1.", "Pass a phase number from board_read.")
    return value


@_tool(
    title="Read Board",
    description=_READ_DESCRIPTION,
    annotations=_annotations("Read Board", read_only=True, destructive=False, idempotent=True, open_world=False),
    structured_output=False,
)
@_logged_request("board_read")
async def board_read(
    path: Annotated[str, Field(description=_PATH_DESCRIPTION, min_length=1)],
    ctx: Context,
    slug: Annotated[str, Field(description="Plan slug; empty lists the boards of the project.")] = "",
    phase: Annotated[int | None, Field(description="Phase number that limits the response to one phase.", ge=1)] = None,
    after: Annotated[int, Field(description="Return only posts with an ID above this value.", ge=0)] = 0,
    limit: Annotated[int, Field(description="Maximum number of posts, 1 to 200.", ge=1, le=MAX_READ_LIMIT)] = 50,
    post_ids: Annotated[
        tuple[Annotated[int, Field(ge=1)], ...],
        Field(description="Post IDs to read in full, at most 20. Ignores phase, after, and limit."),
    ] = (),
    view: Annotated[ReadView, Field(description="Empty for the board, or journal with phase for the phase journal.")] = "",
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    if not slug:
        listed = await run_db(runtime.database.boards, project.id)
        payload = {"boards": [_summary(board) for board in listed], "truncated": False, "result_path": None}
        return _fit(payload, ("boards",), _spill_dir(runtime), f"boards-{project.id}")
    board = await _board(runtime, project.id, slug)
    if post_ids and view:
        raise _invalid("Pass post_ids or view, not both.", "Read the posts with post_ids, or the journal with view.")
    if len(post_ids) > MAX_POST_IDS:
        raise _invalid(
            f"post_ids lists {len(post_ids)} IDs; the limit is {MAX_POST_IDS}.",
            f"Read at most {MAX_POST_IDS} posts for each call; split the IDs across calls.",
        )
    if view == "journal":
        if phase is None:
            raise _invalid("view=journal needs phase.", "Pass phase with a phase number from board_read.")
        journal = await run_db(runtime.database.phase_journal, board.id, phase)
        payload = {**journal, "truncated": False, "result_path": None}
        return _fit(payload, ("posts", "jobs"), _spill_dir(runtime), f"journal-{board.id}-{phase}")
    if post_ids:
        found = await run_db(runtime.database.posts_by_id, board.id, post_ids)
        missing = sorted(set(post_ids) - {item.id for item in found})
        if missing:
            raise _invalid(
                f"Posts {', '.join(map(str, missing))} do not exist on board {slug!r}.",
                "Pass post IDs from the post headers of board_read.",
            )
        payload = {"posts": [{**post_header(item), "body": item.body} for item in found], "truncated": False, "result_path": None}
        return _fit(payload, ("posts",), _spill_dir(runtime), f"posts-{board.id}")
    phases = [dataclasses.asdict(item) for item in board.phases if phase is None or item.number == phase]
    if phase is not None and not phases:
        raise _invalid(f"Phase {phase} does not exist on board {slug!r}.", "Pass a phase number from board_read.")
    claims = {str(number): list(paths) for number, paths in board.claims.items() if phase is None or number == phase}
    checkpoints = [
        {key: value for key, value in dataclasses.asdict(item).items() if key != "board_id"}
        for item in await run_db(runtime.database.checkpoints, board.id)
        if phase is None or item.phase == phase
    ]
    debt = [
        {key: value for key, value in dataclasses.asdict(item).items() if key != "board_id"}
        for item in await run_db(runtime.database.debt, board.id)
        if phase is None or item.phase == phase
    ]
    workspaces = [
        {"phase": item.phase, "state": item.state, "root": item.root, "base_checkpoint": item.base_checkpoint}
        for item in await run_db(runtime.database.workspaces)
        if item.board_id == board.id and (phase is None or item.phase == phase)
    ]
    stale_pulls = [
        dataclasses.asdict(item) for item in await run_db(runtime.database.stale_pulls, board.id)
        if phase is None or item.consumer_phase == phase
    ]
    posts = [post_header(item) for item in await run_db(runtime.database.posts, board.id, phase=phase, after=after, limit=limit)]
    payload = {
        "board": {
            "id": board.id, "slug": board.slug, "status": board.status, "revision": board.revision,
            "state": board.state, "phases": phases, "claims": claims,
            "created_at": board.created_at, "updated_at": board.updated_at,
        },
        "checkpoints": checkpoints,
        "workspaces": workspaces,
        "stale_pulls": stale_pulls,
        "debt": debt,
        "posts": posts,
        "next_after": posts[-1]["id"] if posts else after,
        "truncated": False,
        "result_path": None,
    }
    return _fit(payload, ("posts", "debt"), _spill_dir(runtime), f"board-{board.id}")


async def _remove_workspaces(runtime: Runtime, board_id: str, done_phase: int | None, *, board_done: bool = False) -> None:
    """Remove the workspace of a phase that was set to done, and retry the removals that an earlier write left blocked.

    When the board is DONE, every workspace of the board that is not `removed` goes too.
    """
    numbers: set[int] = {item.phase for item in await run_db(runtime.database.workspaces, "removing") if item.board_id == board_id}
    if board_done:
        numbers |= {
            item.phase for item in await run_db(runtime.database.workspaces)
            if item.board_id == board_id and item.state != "removed"
        }
    if done_phase is not None:
        numbers.add(done_phase)
    for number in sorted(numbers):
        await run_sync(runtime.workspaces.remove, board_id, number)


@_tool(
    title="Write Board",
    description=_WRITE_DESCRIPTION,
    annotations=_annotations("Write Board", read_only=False, destructive=False, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("board_write")
async def board_write(
    path: Annotated[str, Field(description=_PATH_DESCRIPTION, min_length=1)],
    slug: Annotated[str, Field(description="Plan slug, lowercase kebab-case.", min_length=1)],
    op: Annotated[WriteOp, Field(description="create, state, phase, claims, release, debt_add, or debt_remove.")],
    data: Annotated[dict[str, Any], Field(description="Operation data, as the tool description gives for each op.")],
    ctx: Context,
    expected_revision: Annotated[int, Field(description="Board revision from board_read; op=create ignores it.", ge=0)] = 0,
) -> str:
    runtime = _runtime(ctx)
    database = runtime.database
    done_phase: int | None = None
    if op == "state":
        state_data = data.get("state")
        found = [key for key in _ROW_STATE_KEYS if key in data or (isinstance(state_data, dict) and key in state_data)]
        if found:
            raise _invalid(
                f"op=state does not accept {', '.join(found)}; the board keeps them in rows.",
                "Record debt with op=debt_add and op=debt_remove, and a completed phase with op=phase status=done and summary.",
            )
    allowed = _WRITE_KEYS.get(op)
    if allowed is not None and set(data) - allowed:
        raise _invalid(
            f"op={op} does not accept {', '.join(sorted(set(data) - allowed))}.",
            f"Pass only {', '.join(sorted(allowed))} in data.",
        )
    project = await run_sync(runtime.resolve_project, path)
    if op == "create":
        phases = data.get("phases")
        if not isinstance(phases, list):
            raise _invalid("op=create needs data.phases as a list.", "Pass data {phases: [{number, title, files, depends_on}]}.")
        board = await run_db(database.create_board, project.id, slug, phases)
    else:
        current = await _board(runtime, project.id, slug)
        if op == "state":
            if not data:
                raise _invalid("op=state needs status, state, or both.", "Pass data {status, state}.")
            board = await run_db(
                database.write_board_state, current.id, expected_revision,
                status=data.get("status"), state=data.get("state"),
            )
        elif op == "phase":
            fields = {key: value for key, value in data.items() if key != "number"}
            number = _phase_number(data.get("number"), "data.number")
            board = await run_db(database.update_phase, current.id, expected_revision, number, fields)
            done_phase = number if fields.get("status") == "done" else None
        elif op == "debt_add":
            if not {"phase", "item", "owner"} <= set(data):
                raise _invalid("op=debt_add needs data.phase, data.item, and data.owner.", "Pass data {phase, item, owner}.")
            number = _phase_number(data["phase"], "data.phase")
            board = await run_db(
                database.add_debt, current.id, expected_revision, phase=number, item=data["item"], owner=data["owner"],
            )
        elif op == "debt_remove":
            debt_id = data.get("id")
            if not isinstance(debt_id, int) or isinstance(debt_id, bool) or debt_id < 1:
                raise _invalid("op=debt_remove needs data.id as a debt ID from board_read.", "Pass data {id}.")
            board = await run_db(database.remove_debt, current.id, expected_revision, debt_id)
        elif op == "claims":
            raw = data.get("claims")
            if not isinstance(raw, dict) or not all(isinstance(paths, list) for paths in raw.values()):
                raise _invalid("op=claims needs data.claims as an object of path lists.", 'Pass data {claims: {"1": ["src/"]}}.')
            claims: dict[int, list[str]] = {}
            for key, paths in raw.items():
                if not str(key).isdecimal():
                    raise _invalid(f"Claim key {key!r} is not a phase number.", 'Key each path list by its phase number, such as "1".')
                claims[_phase_number(int(key), "Claim key")] = paths
            board = await run_db(database.set_claims, current.id, expected_revision, claims, casefold=CASEFOLD_CLAIMS)
        else:
            number = _phase_number(data.get("phase"), "data.phase")
            board = await run_db(database.release_claims, current.id, expected_revision, number)
        await _remove_workspaces(runtime, board.id, done_phase, board_done=board.status == "DONE")
    return _render_payload(
        {"board": _summary(board)},
        applied=("Board write", board.id, "Read the board with board_read; do not repeat the write."),
    )


@_tool(
    title="Post to Board",
    description=_POST_DESCRIPTION,
    annotations=_annotations("Post to Board", read_only=False, destructive=False, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("board_post")
async def board_post(
    path: Annotated[str, Field(description=_PATH_DESCRIPTION, min_length=1)],
    slug: Annotated[str, Field(description="Plan slug.", min_length=1)],
    kind: Annotated[PostKind, Field(description="prompt, note, journal, review, message, decision, or result.")],
    body: Annotated[str, Field(description="Post text, at most 65536 UTF-8 bytes.", min_length=1)],
    ctx: Context,
    phase: Annotated[int | None, Field(description="Phase number of the post; empty for the whole board.", ge=1)] = None,
    mentions: Annotated[
        tuple[str, ...], Field(description="Mention targets: phase:<N>, job:<id>, role:<name>, or all.", max_length=32),
    ] = (),
) -> str:
    runtime = _runtime(ctx)
    if kind in SERVER_POST_KINDS:
        raise server_kind_error(kind)
    size = len(body.encode("utf-8"))
    if size > MAX_POST_BYTES:
        raise _invalid(f"Post body is {size} bytes; the limit is {MAX_POST_BYTES}.", "Post a shorter summary.")
    project = await run_sync(runtime.resolve_project, path)
    board = await _board(runtime, project.id, slug)
    post = await run_db(
        runtime.database.add_post, board.id, phase=phase, author_kind="coordinator", author_job_id=None,
        kind=kind, body=redact_text(body), mentions=list(mentions),
    )
    runtime.hub.publish("", "board")
    return _render_payload(
        {"post": {"id": post.id, "phase": post.phase, "kind": post.kind, "mentions": list(post.mentions), "created_at": post.created_at}},
        applied=("Board post", str(post.id), "Read the board with board_read; do not post the same text again."),
    )


async def _policy(runtime: Runtime, root: Path) -> CheckpointPolicy:
    try:
        catalog = await run_sync(runtime.catalogs.for_root, root)
    except ValueError as exc:
        raise plan_error(exc) from exc
    return checkpoint_policy(catalog)


from refract.api.mcp import board_checkpoint as _board_checkpoint  # noqa: F401  # pyright: ignore[reportUnusedImport]  # Registers the checkpoint tool; keep last.
