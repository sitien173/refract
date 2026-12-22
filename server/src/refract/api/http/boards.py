"""Dashboard board routes: the board list, one board, a phase journal, a checkpoint diff, and mentions for `refract watch`."""

from __future__ import annotations

import dataclasses
import os
from pathlib import Path
from typing import Any

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.common import (
    DashboardState,
    api_error,
    api_json_response,
    api_runtime,
    check_same_origin_get,
    dashboard_route,
)
from refract.checkpoints import CheckpointMissing, diff
from refract.store.boards import MENTION, BoardView
from refract.store.pool import run_db, run_sync

MENTION_HEAD_CHARS = 120
MAX_PATCH_BYTES = 256 * 1024
MAX_PAGE_POSTS = 500
_NOTHING = "Nothing was changed."


def _not_found(message: str) -> Response:
    return api_error(message, 404, code="not_found", unchanged=_NOTHING)


def _invalid(message: str) -> Response:
    return api_error(message, 400, code="invalid_request", unchanged=_NOTHING)


def _without_board_id(value: Any) -> dict[str, Any]:
    return {key: item for key, item in dataclasses.asdict(value).items() if key != "board_id"}


async def _roots(runtime: Any) -> dict[str, str]:
    return {project.id: project.root for project in await run_db(runtime.database.projects)}


def _summary(board: BoardView, roots: dict[str, str]) -> dict[str, Any]:
    current = board.state.get("current_phase")
    phase = next((item for item in board.phases if item.number == current), None)
    return {
        "id": board.id, "project": roots.get(board.project_id, ""), "slug": board.slug, "status": board.status,
        "current_phase": current, "updated_at": board.updated_at,
        "current_phase_title": phase.title if phase is not None else None,
        "phases_done": sum(1 for item in board.phases if item.status == "done"), "phases_total": len(board.phases),
    }


async def _boards(state: DashboardState, request: Request) -> Response:
    origin_error = check_same_origin_get(request)
    if origin_error is not None:
        return origin_error
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    roots = await _roots(runtime)
    listed = await run_db(runtime.database.boards)
    return api_json_response({"boards": [_summary(board, roots) for board in listed]})


async def _board(state: DashboardState, request: Request) -> Response:
    origin_error = check_same_origin_get(request)
    if origin_error is not None:
        return origin_error
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    raw_after = request.query_params.get("after", "0")
    raw_limit = request.query_params.get("limit", "200")
    if not raw_after.isdecimal() or not raw_limit.isdecimal() or not 1 <= int(raw_limit) <= MAX_PAGE_POSTS:
        return _invalid(f"after must be an integer from 0, and limit an integer from 1 to {MAX_PAGE_POSTS}.")
    board = await run_db(runtime.database.board_by_id, request.path_params["board_id"])
    if board is None:
        return _not_found("Board does not exist.")
    roots = await _roots(runtime)
    posts = await run_db(runtime.database.posts, board.id, after=int(raw_after), limit=int(raw_limit))
    checkpoints = await run_db(runtime.database.checkpoints, board.id)
    board_jobs = await run_db(runtime.database.board_jobs, board.id)
    return api_json_response({
        "board": {
            **_summary(board, roots), "revision": board.revision, "state": board.state,
            "phases": [dataclasses.asdict(phase) for phase in board.phases],
            "claims": {str(number): list(paths) for number, paths in board.claims.items()},
            "created_at": board.created_at,
        },
        "checkpoints": [_without_board_id(item) for item in checkpoints],
        "posts": [_without_board_id(item) for item in posts],
        "jobs": board_jobs,
        "next_after": posts[-1].id if posts else int(raw_after),
    })


async def _diff(state: DashboardState, request: Request) -> Response:
    origin_error = check_same_origin_get(request)
    if origin_error is not None:
        return origin_error
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    board = await run_db(runtime.database.board_by_id, request.path_params["board_id"])
    if board is None:
        return _not_found("Board does not exist.")
    rows = []
    for key in ("base", "target"):
        row = await run_db(runtime.database.checkpoint, request.query_params.get(key, ""))
        if row is None or row.board_id != board.id:
            return _not_found(f"Checkpoint {key} is not on this board.")
        rows.append(row)
    store = runtime.database.results_dir.parent / "checkpoints" / board.project_id
    try:
        result = await run_sync(diff, store, rows[0].manifest_sha, rows[1].manifest_sha)
    except CheckpointMissing:
        return api_error("Checkpoint data is missing from the store.", 409, code="invalid_state", unchanged=_NOTHING)
    data = result.patch.encode("utf-8")
    truncated = len(data) > MAX_PATCH_BYTES
    patch = data[:MAX_PATCH_BYTES].decode("utf-8", errors="ignore") if truncated else result.patch
    return api_json_response({
        "changed": [{"path": item.path, "status": item.status, "binary": item.binary} for item in result.changed],
        "patch": patch,
        "truncated": truncated,
    })


async def _journal(state: DashboardState, request: Request) -> Response:
    origin_error = check_same_origin_get(request)
    if origin_error is not None:
        return origin_error
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    raw_phase = request.path_params["phase"]
    if not raw_phase.isdecimal() or int(raw_phase) < 1:
        return _invalid("phase must be an integer from 1.")
    board = await run_db(runtime.database.board_by_id, request.path_params["board_id"])
    if board is None:
        return _not_found("Board does not exist.")
    if all(item.number != int(raw_phase) for item in board.phases):
        return _not_found("Phase does not exist on this board.")
    return api_json_response(await run_db(runtime.database.phase_journal, board.id, int(raw_phase)))


def _head(body: str) -> str:
    return " ".join(body.split())[:MENTION_HEAD_CHARS]


async def _mentions(state: DashboardState, request: Request) -> Response:
    origin_error = check_same_origin_get(request)
    if origin_error is not None:
        return origin_error
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    root = request.query_params.get("root", "")
    target = request.query_params.get("target", "role:coordinator")
    raw_after = request.query_params.get("after")
    if not root or not MENTION.fullmatch(target) or (raw_after is not None and not raw_after.isdecimal()):
        return api_error("root, target, or after is invalid.", 400, code="invalid_request", unchanged="Nothing was changed.")
    wanted = os.path.normcase(str(Path(root)))
    projects = await run_db(runtime.database.projects)
    project = next((item for item in projects if os.path.normcase(str(Path(item.root))) == wanted), None)
    if project is None:
        return api_json_response({"posts": [], "newest": 0})
    found, newest = await run_db(
        runtime.database.project_mentions, project.id, target, None if raw_after is None else int(raw_after),
    )
    posts = [
        {
            "board": slug, "id": post.id, "phase": post.phase, "kind": post.kind,
            "author": post.author_kind if post.author_job_id is None else f"job:{post.author_job_id}",
            "head": _head(post.body),
        }
        for slug, post in found
    ]
    return api_json_response({"posts": posts, "newest": newest})


def board_routes(state: DashboardState) -> list[Route]:
    def bound(handler: Any) -> Any:
        async def endpoint(request: Request) -> Response:
            return await handler(state, request)

        return endpoint

    return [
        dashboard_route("/dashboard/api/boards", bound(_boards), methods=["GET"]),
        dashboard_route("/dashboard/api/boards/{board_id}/diff", bound(_diff), methods=["GET"]),
        dashboard_route("/dashboard/api/boards/{board_id}/phases/{phase}/journal", bound(_journal), methods=["GET"]),
        dashboard_route("/dashboard/api/boards/{board_id}", bound(_board), methods=["GET"]),
        dashboard_route("/dashboard/api/mentions", bound(_mentions), methods=["GET"]),
    ]
