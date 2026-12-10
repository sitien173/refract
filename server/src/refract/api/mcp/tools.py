"""The job MCP tools: submit, wait, cancel, answer, list.

The config tools target, profile, and agent live in `manage.py` and register through `tool_definitions`.
"""

from __future__ import annotations

import asyncio
import json
import logging
import time
import unicodedata
from collections.abc import Awaitable, Callable, Mapping
from functools import wraps
from pathlib import Path
from typing import Annotated, Any, cast

from mcp.server.mcpserver import Context
from mcp.shared.exceptions import MCPError
from mcp.types import ToolAnnotations
from pydantic import Field

from refract.api.http.steps import MAX_STEP_TITLE_LENGTH, MAX_STEPS, STEP_STATUSES
from refract.api.mcp.listing import agent_entries, profiles_payload, steps_summary
from refract.api.mcp.responses import (
    RefractError,
    _internal_error,
    _render_payload,
    _request_id,
    cap_error_text,
    render_result,
)
from refract.logging_setup import get_logger, log_context
from refract.models import (
    TERMINAL_STATES,
    UNKNOWN_JOB_MESSAGE,
    JobSummary,
    JobView,
    OrchestrationError,
)
from refract.runner.projects import git_root
from refract.runner.submission import plan_error, validate_review_of
from refract.runtime import Runtime
from refract.scheduling.waiting import validate_job_ids
from refract.store.attempts import TOKEN_KEYS, parse_steps
from refract.store.attempts import serialize as serialize_attempt
from refract.store.pool import run_db, run_sync

log = get_logger("server")
_MCP_WAIT_TIMEOUT_S = 3600
_MCP_HEARTBEAT_INTERVAL_S: float = 30.0
_LIST_JOB_ID_ACTION = "Call list with the project path and use a listed job ID."
_FROM_JOB_CONFLICTS = ("prompt", "agent", "profile", "session", "review_of")
_TOOL_DEFINITIONS: list[tuple[Callable[..., Any], dict[str, Any]]] = []

_SUBMIT_DESCRIPTION = (
    "Queue a durable coding job in the Git repository that contains path. Pass agent and a self-contained prompt, or "
    "pass from_job to copy a succeeded, failed, cancelled, or interrupted job. from_job excludes prompt, agent, "
    "profile, session, and review_of. With from_job, set only target, fresh, and reasoning. Without target, the new "
    "job uses the target after the source job's last attempt. A from_job copy of a review job keeps its review_of "
    "exclusion. Pass reasoning to override the profile or target reasoning level for every attempt; empty uses the "
    "profile or target default, or copies the source override with from_job. Pass review_of with 1 to 16 distinct "
    "terminal job IDs to exclude each target whose backend and model match any attempt of a listed job. An empty "
    "review_of list equals omitting it. When no independent target remains, submit returns agent_unrouted. Returns "
    "{job}. Errors: invalid_path, invalid_request, invalid_state, unknown_job, unknown_agent, agent_unrouted, "
    "unknown_profile, config_invalid, targets_unavailable, daemon_stopping, response_too_large."
)
_WAIT_DESCRIPTION = "Wait for any listed job (1 to 16 distinct IDs) to finish or to ask a question; timeout_s=0 reads at once. Nonterminal timeouts are normal; repeat with the same job_ids. job.route_agent is the agent whose profile route the job used. Returns the first ready job as {job,result,truncated,result_path,pending_question,failure_kind,error,next_target,model,duration_ms,tokens,attempts,steps}. result is text; when truncated is true the full text is at result_path. error is the worker or server error text of a failed, cancelled, or interrupted job, cut to at most 2000 characters, else null. steps is the latest attempt's step list or null. Errors: unknown_job, invalid_request, response_too_large."
_LIST_DESCRIPTION = "List active and recent jobs for the Git repository that contains path, with its agents and profiles. Each active row includes steps ({done,total,current} or null). Each agent has name, description, source (global or project), and rules (null means all rules). Each agent also has fallback, the name of its one-level fallback agent or null. profiles has default, available, and issues, a list of {profile,agent,loc,msg} for each profile or entry that the config loader dropped; issues_omitted counts issues cut to fit. Returns {active,recent,agents,profiles}. Errors: invalid_path, config_invalid, response_too_large."
_CANCEL_DESCRIPTION = "Cancel a queued or running job. cancel_status is terminated for a queued job, requested for a running job, and already_terminal for a finished job, which is never changed. Returns {job,cancel_status}. Errors: unknown_job, response_too_large."
_ANSWER_DESCRIPTION = "Deliver a coordinator answer (up to 8192 characters) to a running job's pending question. Returns {job}. Errors: unknown_job, invalid_state, invalid_request, response_too_large."
_PUBLISH_PROGRESS_DESCRIPTION = (
    "Hook-only tool for the Claude Code progress hook to publish Coordinator checklist state for the Git "
    "repository containing path. Coordinators must not call this tool. Returns {ok}. Errors: invalid_path, "
    "invalid_request."
)
_FORBIDDEN_TITLE_CATEGORIES = frozenset({"Cc", "Zl", "Zp"})


def _tool(**options: Any):
    def register(function):
        _TOOL_DEFINITIONS.append((function, options))
        return function
    return register


def tool_definitions() -> list[tuple[Callable[..., Any], dict[str, Any]]]:
    from refract.api.mcp import manage  # noqa: F401  registers target, profile, and agent

    return list(_TOOL_DEFINITIONS)


def _annotations(
    title: str, *, read_only: bool, destructive: bool, idempotent: bool, open_world: bool
) -> ToolAnnotations:
    return ToolAnnotations(
        title=title, read_only_hint=read_only, destructive_hint=destructive,
        idempotent_hint=idempotent, open_world_hint=open_world,
    )


def _runtime(ctx: Context) -> Runtime:
    return cast(Runtime, ctx.request_context.lifespan_context)


def _progress_token_present(context: Any) -> bool:
    if context is None:
        return False
    try:
        request_context = getattr(context, "request_context", None)
        params = getattr(request_context, "params", None) if request_context is not None else None
        meta = params.get("_meta") if isinstance(params, Mapping) else None
        if not isinstance(meta, Mapping):
            return False
        return type(meta.get("progressToken")) in (str, int)
    except Exception:  # noqa: BLE001 - best-effort logging metadata check must not fail tool calls
        return False


def _logged_request[**P, R](operation: str) -> Callable[[Callable[P, Awaitable[R]]], Callable[P, Awaitable[R]]]:
    def decorate(function: Callable[P, Awaitable[R]]) -> Callable[P, Awaitable[R]]:
        @wraps(function)
        async def wrapped(*args: P.args, **kwargs: P.kwargs) -> R:
            context = next(
                (value for value in (*args, *kwargs.values()) if isinstance(value, Context) or hasattr(value, "request_context")),
                None,
            )
            request_id = _request_id(context)
            started_at = time.monotonic()
            extra: dict[str, Any] = {"operation": operation}
            if operation == "wait":
                extra["progress_token_present"] = _progress_token_present(context)
            outcome = "failed"
            error_type = ""
            with log_context(request_id=request_id):
                log.info("MCP tool request started", extra={**extra, "event": "mcp.request_started"})
                try:
                    result = await function(*args, **kwargs)
                    outcome = "success"
                    return result
                except asyncio.CancelledError:
                    outcome = "cancelled"
                    raise
                except (RefractError, MCPError) as exc:
                    error_type = type(exc).__name__
                    raise
                except OrchestrationError as exc:
                    error_type = type(exc).__name__
                    raise RefractError(exc.code, str(exc), exc.next_action, exc.retry_after_s) from exc
                except Exception as exc:
                    error_type = type(exc).__name__
                    raise _internal_error(request_id) from exc
                finally:
                    extra.update(event="mcp.request_finished", outcome=outcome,
                                 duration_ms=round((time.monotonic() - started_at) * 1000, 2))
                    if error_type:
                        extra["error_type"] = error_type
                    log.log(logging.INFO if outcome == "success" else logging.WARNING,
                            "MCP tool request finished", extra=extra)
        return wrapped
    return decorate


def _unknown_job() -> OrchestrationError:
    return OrchestrationError(UNKNOWN_JOB_MESSAGE, code="unknown_job", next_action=_LIST_JOB_ID_ACTION)


def _summary(job: JobView, project_root: str) -> dict[str, Any]:
    return JobSummary(
        id=job.id, project=project_root, agent=job.agent, profile=job.profile, target_id=job.target_id,
        session=job.session, state=job.state, from_job=job.from_job, reasoning=job.reasoning,
        created_at=job.created_at, updated_at=job.updated_at,
    ).model_dump(mode="json")


async def _job_payload(runtime: Runtime, job: JobView) -> dict[str, Any]:
    project = await run_db(runtime.database.project, job.project_id)
    return _summary(job, project.root if project is not None else "")


async def _job_response(runtime: Runtime, job: JobView, *, attempts: bool = False) -> str:
    """The flat `wait` payload, truncated to the byte limit with the full text in `result_path`."""
    full = job.result.text if job.state in TERMINAL_STATES else ""
    failed = job.state in TERMINAL_STATES and job.state != "succeeded" and bool(job.result.error)
    pending = await runtime.ask_registry.pending(job.id)
    job_payload = await _job_payload(runtime, job)
    job_payload["route_agent"] = job.route_agent or job.agent
    attempt_rows = await run_db(runtime.database.job_attempts, job.id)
    latest_steps = parse_steps(attempt_rows[-1].get("steps")) if attempt_rows else None
    payload: dict[str, Any] = {
        "job": job_payload,
        "result": full,
        "truncated": False,
        "result_path": None,
        "pending_question": {"question_id": pending.question_id, "text": pending.text} if pending is not None else None,
        "failure_kind": job.result.failure_kind,
        "error": cap_error_text(job.result.error) if failed else None,
        "next_target": job.result.next_target,
        "model": job.result.model,
        "duration_ms": job.result.duration_ms,
        "tokens": job.result.tokens or dict.fromkeys(TOKEN_KEYS),
        "steps": latest_steps,
    }
    if attempts:
        payload["attempts"] = [serialize_attempt(row) for row in attempt_rows]
    return render_result(payload, full, runtime.database.results_dir, job.id)


@_tool(
    title="Submit Job",
    description=_SUBMIT_DESCRIPTION,
    annotations=_annotations("Submit Job", read_only=False, destructive=True, idempotent=False, open_world=True),
    structured_output=False,
)
@_logged_request("submit")
async def submit(
    path: Annotated[str, Field(description="Absolute or home-relative directory inside the Git repository.", min_length=1)],
    ctx: Context,
    agent: Annotated[str, Field(description="Agent name from list. Required without from_job.")] = "",
    prompt: Annotated[str, Field(description="Self-contained instructions visible to the worker. Required without from_job.")] = "",
    profile: Annotated[str, Field(description="Profile name; empty uses the project's default.")] = "",
    session: Annotated[str, Field(description="Session scope; empty uses the agent name.")] = "",
    fresh: Annotated[bool | None, Field(description="Start a new worker session instead of reusing the session. With from_job, empty copies the source job.")] = None,
    from_job: Annotated[str, Field(description="Terminal job ID to copy. Excludes prompt, agent, profile, session, and review_of.")] = "",
    target: Annotated[str, Field(description="With from_job, the target to pin; empty uses the target after the source job's last attempt.")] = "",
    review_of: Annotated[
        tuple[str, ...],
        Field(description="Terminal job IDs whose attempted backend and model are excluded from this review job; 1 to 16 distinct IDs."),
    ] = (),
    reasoning: Annotated[
        str,
        Field(description="Reasoning level override for every attempt; empty uses the profile or target default, or copies the source override with from_job."),
    ] = "",
) -> str:
    runtime = _runtime(ctx)
    if from_job:
        given = [name for name, value in zip(_FROM_JOB_CONFLICTS, (prompt, agent, profile, session, review_of)) if value]
        if given:
            raise OrchestrationError(
                f"from_job cannot be combined with {', '.join(given)}.",
                code="invalid_request",
                next_action="Pass either from_job, with optional target, fresh, and reasoning, or agent and prompt.",
            )
    elif target:
        raise OrchestrationError(
            "target requires from_job.", code="invalid_request",
            next_action="Pass from_job with target, or remove target.",
        )
    review_ids = validate_review_of(review_of)
    project = await run_sync(runtime.resolve_project, path)
    if from_job:
        submission = await runtime.submit_from_job(
            from_job, project_id=project.id, target=target, fresh=fresh,
            reasoning=reasoning or None,
        )
    else:
        submission = await runtime.submit(
            project.id, agent, prompt, profile=profile, session=session, fresh=bool(fresh),
            review_of=review_ids, reasoning=reasoning,
        )
    job = await run_db(runtime.database.job, submission.job_id)
    if job is None:
        raise _internal_error(_request_id(ctx))
    return _render_payload(
        {"job": _summary(job, project.root)},
        applied=("Job submission", job.id, f"Use job ID {job.id} with wait or list; do not submit the same work again."),
    )


async def _report_progress(ctx: Context, job: JobView, progress: float) -> None:
    await ctx.report_progress(
        progress=progress, total=None, message=json.dumps({"state": job.state}, separators=(",", ":")),
    )


async def _wait_with_progress(runtime: Runtime, ctx: Context, job_ids: list[str], timeout_s: int) -> JobView:
    """Wait for the first ready job, reporting a heartbeat for the first ID; return the job to render."""
    interval = float(_MCP_HEARTBEAT_INTERVAL_S) if _MCP_HEARTBEAT_INTERVAL_S > 0 else 30.0
    wait_task = asyncio.create_task(runtime.wait_jobs(job_ids, timeout_s))
    progress = 0.0
    try:
        while not wait_task.done():
            try:
                await asyncio.wait_for(asyncio.shield(wait_task), timeout=interval)
            except TimeoutError:
                # A coarse clock (Windows) can fire the heartbeat timer in the same tick the wait finishes.
                if wait_task.done():
                    break
                refreshed = await run_db(runtime.database.job, job_ids[0])
                if refreshed is None:
                    raise _unknown_job() from None
                if refreshed.state in TERMINAL_STATES:
                    return refreshed
                progress += 1.0
                await _report_progress(ctx, refreshed, progress)
        return wait_task.result().job
    finally:
        if not wait_task.done():
            wait_task.cancel()
            result, = await asyncio.gather(wait_task, return_exceptions=True)
            if isinstance(result, Exception):
                log.warning("Job wait cleanup failed", exc_info=result,
                            extra={"event": "job.wait_cleanup_failed", "job_ids": job_ids})


@_tool(
    title="Wait for Job",
    description=_WAIT_DESCRIPTION,
    annotations=_annotations("Wait for Job", read_only=True, destructive=False, idempotent=True, open_world=False),
    structured_output=False,
)
@_logged_request("wait")
async def wait(
    job_ids: Annotated[list[str], Field(description="1 to 16 distinct job IDs returned by submit.")],
    ctx: Context,
    timeout_s: Annotated[int, Field(description="Wait duration in seconds; zero reads immediately.", ge=0, le=3600)] = _MCP_WAIT_TIMEOUT_S,
) -> str:
    runtime = _runtime(ctx)
    ids = validate_job_ids(job_ids)
    fetched = [await run_db(runtime.database.job, job_id) for job_id in ids]
    if any(candidate is None for candidate in fetched):
        raise _unknown_job()
    jobs = [candidate for candidate in fetched if candidate is not None]
    job = next((candidate for candidate in jobs if candidate.state in TERMINAL_STATES), jobs[0])
    await _report_progress(ctx, jobs[0], 0.0)
    if job.state not in TERMINAL_STATES and timeout_s > 0:
        job = await _wait_with_progress(runtime, ctx, ids, timeout_s)
    current = await run_db(runtime.database.job, job.id)
    if current is None:
        raise _unknown_job()
    return await _job_response(runtime, current, attempts=True)


@_tool(
    title="Cancel Job",
    description=_CANCEL_DESCRIPTION,
    annotations=_annotations("Cancel Job", read_only=False, destructive=True, idempotent=True, open_world=False),
    structured_output=False,
)
@_logged_request("cancel")
async def cancel(
    job_id: Annotated[str, Field(description="Job ID returned by submit.", min_length=1)],
    ctx: Context,
) -> str:
    runtime = _runtime(ctx)
    status = await runtime.cancel_job(job_id)
    current = await run_db(runtime.database.job, job_id)
    if current is None:
        raise _internal_error(_request_id(ctx))
    return _render_payload(
        {"job": await _job_payload(runtime, current), "cancel_status": status},
        applied=("Job cancellation", job_id, f"Inspect job {job_id} with wait and timeout_s=0; cancellation was applied and must not be repeated blindly."),
    )


@_tool(
    title="Answer Job Question",
    description=_ANSWER_DESCRIPTION,
    annotations=_annotations("Answer Job Question", read_only=False, destructive=False, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("answer")
async def answer(
    job_id: Annotated[str, Field(description="Job ID returned by submit.", min_length=1)],
    answer: Annotated[str, Field(description="Answer to deliver to the running worker.", min_length=1, max_length=8192)],
    ctx: Context,
) -> str:
    runtime = _runtime(ctx)
    await runtime.job_answer(job_id, answer)
    current = await run_db(runtime.database.job, job_id)
    if current is None:
        raise _internal_error(_request_id(ctx))
    return _render_payload(
        {"job": await _job_payload(runtime, current)},
        applied=("Job answer", job_id, f"Use job ID {job_id} with wait; do not repeat the answer blindly."),
    )


@_tool(
    title="List Jobs",
    description=_LIST_DESCRIPTION,
    annotations=_annotations("List Jobs", read_only=True, destructive=False, idempotent=True, open_world=False),
    structured_output=False,
    name="list",
)
@_logged_request("list")
async def list_jobs(
    path: Annotated[str, Field(description="Absolute or home-relative directory inside the Git repository.", min_length=1)],
    ctx: Context,
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    active, recent, _more_recent = await run_db(runtime.database.job_overview, project.id)
    try:
        catalog = await run_sync(runtime.catalogs.for_root, Path(project.root))
    except ValueError as exc:
        raise plan_error(exc) from exc
    return _render_payload(profiles_payload({
        "active": [
            {**_summary(runtime.database.job_view(record), project.root), "steps": steps_summary(record.get("steps"))}
            for record in active
        ],
        "recent": [_summary(runtime.database.job_view(record), project.root) for record in recent],
        "agents": await run_sync(agent_entries, catalog.home, Path(project.root)),
    }, catalog))


def _validate_progress_title(value: Any, label: str) -> str:
    if not isinstance(value, str):
        raise OrchestrationError(
            f"{label} must be a string.",
            code="invalid_request",
            next_action=f"Pass {label} as a non-blank string of at most {MAX_STEP_TITLE_LENGTH} characters.",
        )
    if any(unicodedata.category(ch) in _FORBIDDEN_TITLE_CATEGORIES for ch in value):
        raise OrchestrationError(
            f"{label} must not contain control characters.",
            code="invalid_request",
            next_action=f"Remove control characters from {label} and retry.",
        )
    if not value.strip():
        raise OrchestrationError(
            f"{label} must not be blank.",
            code="invalid_request",
            next_action=f"Pass a non-blank {label}.",
        )
    if len(value) > MAX_STEP_TITLE_LENGTH:
        raise OrchestrationError(
            f"{label} must be at most {MAX_STEP_TITLE_LENGTH} characters.",
            code="invalid_request",
            next_action=f"Shorten {label} to at most {MAX_STEP_TITLE_LENGTH} characters.",
        )
    return value


def _validate_progress_steps(raw_steps: Any) -> list[dict[str, str]]:
    if not isinstance(raw_steps, list) or not 1 <= len(raw_steps) <= MAX_STEPS:
        raise OrchestrationError(
            f"steps must be a list of 1 to {MAX_STEPS} items.",
            code="invalid_request",
            next_action=f"Pass between 1 and {MAX_STEPS} step objects.",
        )
    validated: list[dict[str, str]] = []
    for index, item in enumerate(raw_steps, start=1):
        if not isinstance(item, dict) or set(item) != {"title", "status"}:
            raise OrchestrationError(
                f"step {index} must have only title and status.",
                code="invalid_request",
                next_action="Give each step object only title and status keys.",
            )
        step_title = _validate_progress_title(item.get("title"), f"step {index} title")
        status = item.get("status")
        if not isinstance(status, str) or status not in STEP_STATUSES:
            raise OrchestrationError(
                f"step {index} status is invalid.",
                code="invalid_request",
                next_action="Use pending, in_progress, done, skipped, or failed for each step status.",
            )
        validated.append({"title": step_title, "status": status})
    return validated


@_tool(
    title="Publish Coordinator Progress",
    description=_PUBLISH_PROGRESS_DESCRIPTION,
    annotations=_annotations(
        "Publish Coordinator Progress",
        read_only=False,
        destructive=False,
        idempotent=True,
        open_world=False,
    ),
    structured_output=False,
)
@_logged_request("publish_progress")
async def publish_progress(
    path: Annotated[str, Field(description="Absolute or home-relative directory inside the Git repository.", min_length=1)],
    title: Annotated[str, Field(description="Non-blank heading without control characters, at most 80 characters.")],
    steps: Annotated[
        list[dict[str, Any]],
        Field(description="1 to 12 checklist items, each with title and status (pending, in_progress, done, skipped, failed)."),
    ],
    ctx: Context,
) -> str:
    runtime = _runtime(ctx)
    validated_title = _validate_progress_title(title, "title")
    validated_steps = _validate_progress_steps(steps)
    root = await run_sync(git_root, path)
    runtime.publish_progress(root.as_posix(), validated_title, validated_steps)
    return _render_payload({"ok": True})
