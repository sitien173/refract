"""State-changing dashboard routes: cancel, submit from a job, answer, progress close, and shutdown."""

from __future__ import annotations

import contextlib
import dataclasses
import hmac
from typing import Any

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.common import (
    RUNTIME_INACTIVE,
    DashboardState,
    api_error,
    api_json_response,
    check_csrf,
    dashboard_route,
    loopback_route,
    map_orchestration_error,
    parse_json_body,
    runtime_of,
)
from refract.models import OrchestrationError
from refract.store.pool import run_db

_DAEMON_NOT_STOPPED = "The daemon was not stopped."
_FROM_JOB_CONFLICTS = ("prompt", "agent", "profile", "session")
_FROM_JOB_FIELDS = frozenset({"from_job", "target", "fresh"})
MAX_CSRF_DRAIN_BYTES = 64 * 1024


async def _drain_body(request: Request) -> None:
    """Read and discard up to ``MAX_CSRF_DRAIN_BYTES`` of the body, without buffering it.

    If the server closes the connection before it reads the body, the client gets a connection
    reset when its body arrives, and Windows then drops the 403 that the client has not read.
    The bound is deliberate: the dashboard and CLI never send a body this large, so only an
    abnormal client can lose the reply, and a rejected request cannot make the daemon read an
    unbounded body.
    """
    drained = 0
    # The 403 stays the result after any read error, for example ClientDisconnect.
    with contextlib.suppress(Exception):
        async for chunk in request.stream():
            drained += len(chunk)
            if drained >= MAX_CSRF_DRAIN_BYTES:
                break


async def _post_preamble(state: DashboardState, request: Request) -> tuple[Any, dict[str, Any]] | Response:
    csrf_err = check_csrf(request)
    if csrf_err is not None:
        await _drain_body(request)
        return csrf_err

    body, body_err = await parse_json_body(request)
    if body_err is not None:
        return body_err
    assert body is not None

    try:
        return runtime_of(state), body
    except RuntimeError:
        return api_error(RUNTIME_INACTIVE, 503, code="runtime_unavailable")


async def _cancel(state: DashboardState, request: Request) -> Response:
    preamble = await _post_preamble(state, request)
    if isinstance(preamble, Response):
        return preamble
    runtime, _ = preamble

    try:
        result = await runtime.cancel(request.path_params["job_id"])
        return api_json_response({"job_id": result.job_id, "state": result.state, "success": result.success})
    except OrchestrationError as exc:
        return map_orchestration_error(exc)


async def _dismiss(state: DashboardState, request: Request) -> Response:
    preamble = await _post_preamble(state, request)
    if isinstance(preamble, Response):
        return preamble
    runtime, body = preamble

    unknown = sorted(set(body) - {"dismissed"})
    if unknown:
        return api_error(
            f"Unsupported field: {', '.join(unknown)}.", 400, code="invalid_request",
        )
    dismissed = body.get("dismissed")
    if not isinstance(dismissed, bool):
        return api_error("dismissed must be a boolean", 400, code="invalid_request")

    job_id = request.path_params["job_id"]
    outcome = await run_db(runtime.database.set_job_dismissed, job_id, dismissed)
    if outcome == "unknown_job":
        return api_error("Job not found", 404, code="unknown_job")
    if outcome == "invalid_state":
        return api_error(
            "Only failed, cancelled, or interrupted jobs can be dismissed.",
            409,
            code="invalid_state",
        )
    return api_json_response({"job_id": job_id, "dismissed": dismissed})


async def _close_progress(state: DashboardState, request: Request) -> Response:
    preamble = await _post_preamble(state, request)
    if isinstance(preamble, Response):
        return preamble
    runtime, body = preamble

    unknown = sorted(set(body) - {"repo_root", "updated_at"})
    if unknown:
        return api_error(
            f"Unsupported field: {', '.join(unknown)}.", 400, code="invalid_request",
        )
    repo_root = body.get("repo_root")
    updated_at = body.get("updated_at")
    if not isinstance(repo_root, str) or not repo_root.strip():
        return api_error("repo_root must be a non-empty string", 400, code="invalid_request")
    if not isinstance(updated_at, str) or not updated_at.strip():
        return api_error("updated_at must be a non-empty string", 400, code="invalid_request")
    return api_json_response({"closed": runtime.close_progress(repo_root, updated_at)})


async def _submit_from_job(state: DashboardState, request: Request) -> Response:
    """Queue a copy of a terminal job through the `submit(from_job=...)` path the MCP tool uses."""
    preamble = await _post_preamble(state, request)
    if isinstance(preamble, Response):
        return preamble
    runtime, body = preamble

    if "workflow" in body:
        return api_error(
            "The retry action no longer accepts workflow.", 400, code="invalid_request",
            recovery="Pass agent instead of workflow.",
        )
    # Same rule as the MCP `submit` tool: an empty string counts as unset.
    given = [name for name in _FROM_JOB_CONFLICTS if body.get(name, "") != ""]
    if given:
        return api_error(
            f"from_job cannot be combined with {', '.join(given)}.", 400, code="invalid_request",
            recovery="Pass either from_job, with optional target and fresh, or agent and prompt.",
        )
    unknown = sorted(set(body) - _FROM_JOB_FIELDS - set(_FROM_JOB_CONFLICTS))
    if unknown:
        return api_error(
            f"Unsupported field: {', '.join(unknown)}.", 400, code="invalid_request",
            recovery="Pass only from_job, target and fresh.",
        )
    from_job = body.get("from_job")
    if not isinstance(from_job, str) or not from_job:
        return api_error("from_job must be a non-empty string", 400, code="invalid_request")
    target = body.get("target", "")
    if not isinstance(target, str):
        return api_error("target must be a string", 400, code="invalid_request")
    fresh = body.get("fresh")
    if fresh is not None and not isinstance(fresh, bool):
        return api_error("fresh must be a boolean", 400, code="invalid_request")

    try:
        result = await runtime.submit_from_job(from_job, target=target, fresh=fresh)
        return api_json_response({"job_id": result.job_id, "state": result.state, "from_job": from_job})
    except OrchestrationError as exc:
        return map_orchestration_error(exc)


async def _answer(state: DashboardState, request: Request) -> Response:
    preamble = await _post_preamble(state, request)
    if isinstance(preamble, Response):
        return preamble
    runtime, body = preamble

    question_id = body.get("question_id")
    if not isinstance(question_id, str) or not question_id:
        return api_error("question_id must be a non-empty string", 400, code="invalid_request")

    answer = body.get("answer")
    if not isinstance(answer, str) or not answer:
        return api_error("answer must be a non-empty string", 400, code="invalid_request")

    try:
        result = await runtime.job_answer(
            request.path_params["job_id"], answer, expected_question_id=question_id, author_kind="user",
        )
        return api_json_response({"job_id": result.job_id, "state": result.state, "success": result.success})
    except OrchestrationError as exc:
        return map_orchestration_error(exc)


def _has_daemon_token(state: DashboardState, request: Request) -> bool:
    scheme, _, supplied = request.headers.get("authorization", "").partition(" ")
    expected = state.shutdown_token
    return bool(expected) and scheme.lower() == "bearer" and hmac.compare_digest(supplied.encode(), expected.encode())


async def _prune_workspaces(state: DashboardState, request: Request) -> Response:
    """List the workspaces that `refract workspace prune` selects, and remove them when the body says `remove`.

    Bearer token only, as for the stop command. The body is ``{"older_than_days": N, "remove": bool}``.
    """
    unchanged = "No workspace was removed."
    if not _has_daemon_token(state, request):
        return api_error(
            "Unauthorized", 401, code="unauthorized", unchanged=unchanged,
            recovery="Read the token from daemon.json in the Refract home directory.",
        )
    body, body_err = await parse_json_body(request, unchanged=unchanged)
    if body_err is not None:
        return body_err
    assert body is not None
    days, remove = body.get("older_than_days"), body.get("remove")
    if set(body) != {"older_than_days", "remove"}:
        return api_error(
            "The body must hold exactly older_than_days and remove.", 400, code="invalid_request", unchanged=unchanged,
        )
    if not isinstance(days, int) or isinstance(days, bool) or days < 0:
        return api_error("older_than_days must be an integer of 0 or more", 400, code="invalid_request", unchanged=unchanged)
    if not isinstance(remove, bool):
        return api_error("remove must be a boolean", 400, code="invalid_request", unchanged=unchanged)
    try:
        runtime = runtime_of(state)
    except RuntimeError:
        return api_error(RUNTIME_INACTIVE, 503, code="runtime_unavailable", unchanged=unchanged)
    entries = await runtime.workspaces.prune(days, remove=remove)
    return api_json_response({"workspaces": [dataclasses.asdict(entry) for entry in entries]})


async def _shutdown(state: DashboardState, request: Request) -> Response:
    """Latch the daemon shut for the stop command; bearer token only, no browser CSRF flow.

    The optional body ``{"force": true}`` stops the daemon even when jobs are queued or running.
    """
    if not _has_daemon_token(state, request):
        return api_error(
            "Unauthorized",
            401,
            code="unauthorized",
            unchanged=_DAEMON_NOT_STOPPED,
            recovery="Read the token from daemon.json in the Refract home directory.",
        )
    body, body_err = await parse_json_body(request, unchanged=_DAEMON_NOT_STOPPED)
    if body_err is not None:
        return body_err
    assert body is not None
    force = body.get("force", False)
    if not isinstance(force, bool):
        return api_error("force must be a boolean", 400, code="invalid_request", unchanged=_DAEMON_NOT_STOPPED)
    try:
        runtime = runtime_of(state)
    except RuntimeError:
        return api_error(RUNTIME_INACTIVE, 503, code="runtime_unavailable", unchanged=_DAEMON_NOT_STOPPED)
    if state.request_exit is None:
        return api_error("Daemon cannot exit on request", 503, code="shutdown_unavailable", unchanged=_DAEMON_NOT_STOPPED)
    result = runtime.shutdown_if_idle(force=force)
    if result["stopping"]:
        state.request_exit()
    return api_json_response(result)


def action_routes(state: DashboardState) -> list[Route]:
    async def shutdown(request: Request) -> Response:
        return await _shutdown(state, request)

    async def cancel(request: Request) -> Response:
        return await _cancel(state, request)

    async def dismiss(request: Request) -> Response:
        return await _dismiss(state, request)

    async def submit_from_job(request: Request) -> Response:
        return await _submit_from_job(state, request)

    async def answer(request: Request) -> Response:
        return await _answer(state, request)

    async def close_progress(request: Request) -> Response:
        return await _close_progress(state, request)

    async def prune_workspaces(request: Request) -> Response:
        return await _prune_workspaces(state, request)

    return [
        dashboard_route("/dashboard/api/jobs/{job_id}/cancel", cancel, methods=["POST"]),
        dashboard_route("/dashboard/api/jobs/{job_id}/dismiss", dismiss, methods=["POST"]),
        dashboard_route("/dashboard/api/jobs", submit_from_job, methods=["POST"]),
        dashboard_route("/dashboard/api/jobs/{job_id}/answer", answer, methods=["POST"]),
        dashboard_route("/dashboard/api/progress/close", close_progress, methods=["POST"]),
        loopback_route("/dashboard/api/shutdown", shutdown, methods=["POST"]),
        loopback_route("/dashboard/api/workspaces/prune", prune_workspaces, methods=["POST"]),
    ]
