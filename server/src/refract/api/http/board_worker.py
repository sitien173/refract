"""Worker-facing board routes: POST /board/prompt, /board/context, and /board/post.

Each request carries the job's ask token. The server derives the board, phase, agent, and author from the job
that the token belongs to, so a worker reads and posts only on its own board.
"""

from __future__ import annotations

import dataclasses
from typing import Any

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.common import (
    DashboardState,
    error,
    json_response,
    loopback_route,
    map_orchestration_error,
    read_worker_body,
    runtime_error,
    runtime_of,
)
from refract.logging_setup import redact_text
from refract.models import JobView, OrchestrationError
from refract.scheduling.asks import AskAuthError
from refract.store.boards import MAX_POST_BYTES, BoardView, PostView
from refract.store.pool import run_db

WORKER_POST_KINDS = frozenset({"note", "message"})
CONTEXT_LIMIT = 50


@dataclasses.dataclass(frozen=True)
class _Caller:
    runtime: Any
    token: str
    job: JobView
    board: BoardView
    body: dict[str, Any]


def _post_payload(post: PostView) -> dict[str, Any]:
    return {key: value for key, value in dataclasses.asdict(post).items() if key != "board_id"}


def _invalid(message: str) -> Response:
    return error(message, 400, code="invalid_request")


async def _caller(state: DashboardState, request: Request) -> _Caller | Response:
    try:
        runtime = runtime_of(state)
    except RuntimeError:
        return runtime_error()
    body = await read_worker_body(request)
    if isinstance(body, Response):
        return body
    token = body.get("token")
    if not isinstance(token, str) or not token:
        return _invalid("token must be a non-empty string")
    registry = getattr(runtime, "ask_registry", None)
    if registry is None:
        return runtime_error()
    try:
        job_id = registry.validate_token(token)
    except AskAuthError:
        return error("Forbidden", 403, code="forbidden")
    job = await run_db(runtime.database.job, job_id)
    board = None if job is None or job.board_id is None else await run_db(runtime.database.board_by_id, job.board_id)
    if job is None or board is None or job.phase is None:
        return error("This job is not bound to a board phase.", 409, code="invalid_state")
    return _Caller(runtime, token, job, board, body)


def board_worker_routes(state: DashboardState) -> list[Route]:
    async def prompt(request: Request) -> Response:
        caller = await _caller(state, request)
        if isinstance(caller, Response):
            return caller
        post = await run_db(caller.runtime.database.last_post, caller.board.id, phase=caller.job.phase, kind="prompt")
        if post is None:
            return error(f"Phase {caller.job.phase} has no prompt post yet.", 404, code="not_found")
        return json_response({"board": caller.board.slug, "phase": caller.job.phase, "post": _post_payload(post)})

    async def context(request: Request) -> Response:
        caller = await _caller(state, request)
        if isinstance(caller, Response):
            return caller
        database = caller.runtime.database
        job = caller.job
        reader = f"job:{job.id}"
        depends_on = next((item.depends_on for item in caller.board.phases if item.number == job.phase), ())
        targets = [reader, f"phase:{job.phase}", f"role:{job.agent}", "all"]
        after = await run_db(database.last_read, caller.board.id, reader)
        posts = await run_db(
            database.context_posts, caller.board.id, phase=job.phase, depends_on=depends_on, targets=targets,
            after=after, limit=CONTEXT_LIMIT + 1,
        )
        more = len(posts) > CONTEXT_LIMIT
        posts = posts[:CONTEXT_LIMIT]
        if posts:
            await run_db(database.mark_read, caller.board.id, reader, posts[-1].id)
        shown = [post for post in posts if post.author_job_id != job.id]
        return json_response({"board": caller.board.slug, "posts": [_post_payload(post) for post in shown], "more": more})

    async def post(request: Request) -> Response:
        caller = await _caller(state, request)
        if isinstance(caller, Response):
            return caller
        kind = caller.body.get("kind")
        text = caller.body.get("body")
        mentions = caller.body.get("mentions", [])
        if kind not in WORKER_POST_KINDS:
            return _invalid("Workers can post only note or message.")
        if not isinstance(text, str) or not text.strip():
            return _invalid("body must be a non-empty string")
        if len(text.encode("utf-8")) > MAX_POST_BYTES:
            return _invalid(f"body is above {MAX_POST_BYTES} bytes; post a shorter summary")
        if caller.token in text:
            return _invalid("body must not contain the job token")
        if not isinstance(mentions, list) or not all(isinstance(item, str) for item in mentions):
            return _invalid("mentions must be a list of strings")
        try:
            created = await run_db(
                caller.runtime.database.add_post, caller.board.id, phase=caller.job.phase, author_kind="job",
                author_job_id=caller.job.id, kind=kind, body=redact_text(text), mentions=mentions,
            )
        except OrchestrationError as exc:
            return map_orchestration_error(exc)
        caller.runtime.hub.publish("", "board")
        return json_response({"post": {"id": created.id, "phase": created.phase, "kind": created.kind, "mentions": list(created.mentions)}})

    return [
        loopback_route("/board/prompt", prompt, methods=["POST"]),
        loopback_route("/board/context", context, methods=["POST"]),
        loopback_route("/board/post", post, methods=["POST"]),
    ]
