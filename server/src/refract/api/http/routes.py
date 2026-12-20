"""Loopback-only dashboard pages and read API routes."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
from typing import Any

from starlette.requests import Request
from starlette.responses import FileResponse, Response
from starlette.routing import Route

from refract import updater
from refract.api.http.actions import action_routes
from refract.api.http.ask import ask_routes
from refract.api.http.board_worker import board_worker_routes
from refract.api.http.boards import board_routes
from refract.api.http.common import (
    DASHBOARD_HEADER,
    DASHBOARD_HEADER_VALUE,
    NOTHING_MODIFIED,
    DashboardState,
    api_error,
    api_json_response,
    api_runtime,
    dashboard_route,
)
from refract.api.http.events import event_routes
from refract.api.http.insights import get_stats
from refract.api.http.overview import get_overview
from refract.api.http.repos import REMOVED_WORKTREES_GROUP, repo_compare_key
from refract.api.http.session_ask import session_ask_routes
from refract.api.http.steps import steps_routes
from refract.models import TERMINAL_STATES
from refract.quotas import PROVIDERS
from refract.store.jobs import MAX_SEARCH_LENGTH
from refract.store.pool import run_sync
from refract.store.schema import utc_now

_APP_STATIC_DIR = Path(__file__).resolve().parents[2] / "dashboard_static" / "app"
_OUTPUT_PAGE = 500
_LIVE_JOBS_LIMIT = 50
_LIVE_LATEST_LIMIT = 3
_LIVE_TEXT_LIMIT = 200


def _build_repo_options(
    state: DashboardState,
    projects: list[dict[str, Any]],
    *,
    show_removed: bool = False,
) -> tuple[list[dict[str, Any]], dict[str, list[str]], list[str], bool]:
    """Group `options.projects` into `options.repos` and map repo compare keys to project IDs."""
    groups: dict[str, tuple[str, list[dict[str, Any]]]] = {}
    project_ids_by_repo: dict[str, list[str]] = {}
    removed_project_ids: list[str] = []
    unmapped = False

    for project in projects:
        root = project["root"]
        info = state.repos.lookup(root) if root else None
        if info is None:
            if root:
                unmapped = True
            repo_root = root
            branch = ""
            removed = False
        else:
            repo_root = info.repo_root
            branch = info.branch
            removed = info.removed

        is_removed = removed or repo_compare_key(repo_root) == REMOVED_WORKTREES_GROUP
        if is_removed:
            removed_project_ids.append(project["id"])
            if not show_removed:
                continue

        key = repo_compare_key(repo_root)
        if key not in groups:
            groups[key] = (repo_root, [])
            project_ids_by_repo[key] = []
        groups[key][1].append({
            "project_id": project["id"],
            "root": root,
            "branch": branch,
            "removed": removed,
        })
        project_ids_by_repo[key].append(project["id"])

    repos_list: list[dict[str, Any]] = []
    for repo_key, (repo_root, worktrees) in sorted(
        groups.items(),
        key=lambda item: (item[1][0] == REMOVED_WORKTREES_GROUP, item[1][0]),
    ):
        worktrees.sort(
            key=lambda wt: (
                wt["removed"],
                repo_compare_key(wt["root"]) != repo_key,
                wt["root"],
                wt["project_id"],
            )
        )
        repos_list.append({"root": repo_root, "worktrees": worktrees})

    return repos_list, project_ids_by_repo, removed_project_ids, unmapped


def _annotate_job_repos(state: DashboardState, jobs: list[dict[str, Any]]) -> bool:
    """Attach `repo_root`, `branch`, and `removed` to each job summary; return True if any root was unmapped."""
    unmapped = False
    for job in jobs:
        root = job.get("project_root") or ""
        info = state.repos.lookup(root) if root else None
        if info is None:
            if root:
                unmapped = True
            job["repo_root"] = None
            job["branch"] = None
            job["removed"] = None
        else:
            job["repo_root"] = info.repo_root
            job["branch"] = info.branch
            job["removed"] = info.removed
    return unmapped


def _jobs(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime

    limit_val = 100
    limit_param = request.query_params.get("limit")
    if limit_param is not None and limit_param != "":
        try:
            limit_val = int(limit_param)
            if limit_val <= 0 or limit_val > 200:
                return api_error(
                    "limit must be between 1 and 200", 400, code="invalid_request", unchanged=NOTHING_MODIFIED
                )
        except ValueError:
            return api_error("limit must be an integer", 400, code="invalid_request", unchanged=NOTHING_MODIFIED)

    query = request.query_params
    project_id = query.get("project") or None
    repo = query.get("repo") or None
    if repo is not None and project_id is not None:
        return api_error(
            "Cannot combine repo and project filters",
            400,
            code="invalid_request",
            unchanged=NOTHING_MODIFIED,
        )

    q = query.get("q") or None
    if q is not None and len(q) > MAX_SEARCH_LENGTH:
        return api_error(
            f"q must be at most {MAX_SEARCH_LENGTH} characters",
            400,
            code="invalid_request",
            unchanged=NOTHING_MODIFIED,
        )

    show_dismissed = query.get("show_dismissed") == "1"
    show_removed = query.get("show_removed") == "1"
    options = runtime.database.job_filter_options()
    repos_options, project_ids_by_repo, removed_project_ids, unmapped = _build_repo_options(
        state, options["projects"], show_removed=show_removed
    )
    project_ids = project_ids_by_repo.get(repo_compare_key(repo), []) if repo is not None else None

    try:
        jobs, next_cursor = runtime.database.job_summaries(
            state=query.get("state") or None,
            project_id=project_id,
            project_ids=project_ids,
            agent=query.get("agent") or None,
            target=query.get("target") or None,
            q=q,
            cursor=query.get("cursor") or None,
            limit=limit_val,
            show_dismissed=show_dismissed,
            excluded_project_ids=None if show_removed else removed_project_ids,
        )
    except ValueError as exc:
        return api_error(str(exc), 400, code="invalid_request", unchanged=NOTHING_MODIFIED)

    if _annotate_job_repos(state, jobs) or unmapped:
        state.signal_repo_refresh()

    options["repos"] = repos_options
    return api_json_response({
        "jobs": jobs,
        "next_cursor": next_cursor,
        "options": options,
    })


def _job_detail(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime

    job_id = request.path_params["job_id"]
    detail = runtime.database.job_detail(job_id)
    if detail is None:
        return api_error("Job not found", 404, code="unknown_job", unchanged=NOTHING_MODIFIED)

    pending = runtime.ask_registry.get_pending(job_id)
    detail["pending_question"] = None if pending is None else {"question_id": pending.question_id, "text": pending.text}
    return api_json_response(detail)


def _job_output(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime

    job_id = request.path_params["job_id"]
    job = runtime.database.job_record(job_id)
    if job is None:
        return api_error("Job not found", 404, code="unknown_job", unchanged=NOTHING_MODIFIED)

    after_str = request.query_params.get("after")
    after = 0
    if after_str:
        try:
            after = int(after_str)
        except ValueError:
            return api_error("after must be an integer", 400, code="invalid_request", unchanged=NOTHING_MODIFIED)
        if after < 0:
            return api_error(
                "after must be a non-negative integer", 400, code="invalid_request", unchanged=NOTHING_MODIFIED
            )

    # The store reader stops at `jobs.events_committed`, so lines past the cursor are never served.
    events, last_seq, has_more, available = runtime.database.read_stream(job_id, after, _OUTPUT_PAGE)
    return api_json_response({
        "events": events,
        "next": last_seq,
        "has_more": has_more,
        "available": available,
        "state": job["state"],
        "terminal": job["state"] in TERMINAL_STATES,
    })


def _targets(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime

    return api_json_response({
        "targets": [target.model_dump() for target in runtime.targets()],
        "config": runtime.config_health.model_dump(),
    })


def _live_event(event: dict[str, Any]) -> dict[str, Any]:
    data = event.get("data")
    text = data if isinstance(data, str) else json.dumps(data, ensure_ascii=False, separators=(",", ":"))
    kind = event.get("kind")
    return {
        "seq": event["seq"],
        "ts": event.get("ts"),
        "kind": kind if isinstance(kind, str) else ("" if kind is None else str(kind)),
        "text": text[:_LIVE_TEXT_LIMIT],
    }


def _live(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime

    counts = runtime.database.active_job_counts()
    rows = runtime.database.live_jobs(limit=_LIVE_JOBS_LIMIT)
    ask_registry = getattr(runtime, "ask_registry", None)
    live_jobs = [
        {
            **row,
            "pending_question": ask_registry is not None and ask_registry.get_pending(row["id"]) is not None,
            "latest": [
                _live_event(event)
                for event in runtime.database.tail_stream(
                    row["id"], _LIVE_LATEST_LIMIT, committed=row["events_committed"]
                )
            ],
        }
        for row in rows
    ]
    return api_json_response({
        "generated_at": utc_now(),
        "counts": counts,
        "jobs": live_jobs,
    })


def _overview(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    return api_json_response(
        get_overview(
            runtime.database,
            runtime.ask_registry,
            progress_board=getattr(runtime, "progress_board", None),
            repos=state.repos,
            on_unmapped=state.signal_repo_refresh,
        )
    )


def _stats(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    try:
        days = int(request.query_params.get("days", "7"))
    except ValueError:
        return api_error("days must be one of 1, 7, 30, or 365", 400, code="invalid_request")
    try:
        offset = int(request.query_params.get("tz_offset_minutes", "0"))
    except ValueError:
        return api_error("tz_offset_minutes must be an integer", 400, code="invalid_request")
    try:
        return api_json_response(get_stats(runtime.database, days, offset, repos=state.repos))
    except ValueError as exc:
        return api_error(str(exc), 400, code="invalid_request")


async def _quotas(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    monitor = runtime.quotas
    probing = bool(monitor.probing_enabled())
    force = request.query_params.get("refresh") == "1"
    providers = list(
        await asyncio.gather(
            *(run_sync(monitor.read, provider, force=force) for provider in PROVIDERS)
        )
    )
    return api_json_response({
        "probing": probing,
        "providers": providers,
        "poll_interval_s": monitor.ttl_s,
    })


def _update(state: DashboardState, request: Request) -> Response:
    runtime = api_runtime(state)
    if isinstance(runtime, Response):
        return runtime
    latest = (
        None
        if updater.update_check_disabled()
        else updater.read_update_status(runtime.config.home)
    )
    return api_json_response({
        "update_available": latest is not None,
        "latest_version": latest,
    })


def _api_fallback(request: Request) -> Response:
    return api_error(
        "Not found",
        404,
        code="not_found",
        unchanged=NOTHING_MODIFIED,
        recovery="Check the API URL.",
    )


def _app_shell(request: Request) -> Response:
    try:
        root = _APP_STATIC_DIR.resolve(strict=True)
        index = (root / "index.html").resolve(strict=True)
    except (OSError, RuntimeError):
        return Response(status_code=404)
    if not index.is_relative_to(root) or not index.is_file():
        return Response(status_code=404)
    return FileResponse(index, media_type="text/html", headers={
        "Cache-Control": "no-cache",
        "X-Content-Type-Options": "nosniff",
    })


def _app_asset(request: Request) -> Response:
    relative = request.path_params.get("path", "")
    try:
        root = (_APP_STATIC_DIR / "assets").resolve(strict=True)
        asset = (root / relative).resolve(strict=True)
    except (OSError, RuntimeError, ValueError):
        return Response(status_code=404)
    if not asset.is_relative_to(root) or not asset.is_file():
        return Response(status_code=404)
    return FileResponse(asset, headers={
        "Cache-Control": "public, max-age=31536000, immutable",
        "X-Content-Type-Options": "nosniff",
    })


def _app_routes() -> list[Route]:
    return [
        dashboard_route("/dashboard/assets", _app_asset, methods=["GET"], session_required=False),
        dashboard_route("/dashboard/assets/{path:path}", _app_asset, methods=["GET"], session_required=False),
        dashboard_route("/dashboard", _app_shell, methods=["GET"], session_required=False),
        dashboard_route("/dashboard/", _app_shell, methods=["GET"], session_required=False),
        dashboard_route("/dashboard/{path:path}", _app_shell, methods=["GET"], session_required=False),
    ]


def _api_routes(state: DashboardState) -> list[Route]:
    def bound(handler: Any) -> Any:
        return lambda request: handler(state, request)

    async def quotas(request: Request) -> Response:
        return await _quotas(state, request)

    all_methods = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"]

    # Fallback for unknown /dashboard/api/* routes and unsupported HTTP methods on
    # registered API routes (which Starlette falls through to match here as JSON 404).
    return [
        dashboard_route("/dashboard/api/live", bound(_live), methods=["GET"]),
        dashboard_route("/dashboard/api/overview", bound(_overview), methods=["GET"]),
        dashboard_route("/dashboard/api/stats", bound(_stats), methods=["GET"]),
        dashboard_route("/dashboard/api/quotas", quotas, methods=["GET"]),
        dashboard_route("/dashboard/api/jobs", bound(_jobs), methods=["GET"]),
        dashboard_route("/dashboard/api/jobs/{job_id}/output", bound(_job_output), methods=["GET"]),
        dashboard_route("/dashboard/api/jobs/{job_id}", bound(_job_detail), methods=["GET"]),
        dashboard_route("/dashboard/api/targets", bound(_targets), methods=["GET"]),
        dashboard_route("/dashboard/api/update", bound(_update), methods=["GET"]),
        dashboard_route("/dashboard/api", _api_fallback, methods=all_methods),
        dashboard_route("/dashboard/api/{rest:path}", _api_fallback, methods=all_methods),
    ]


def register_dashboard_routes(state: DashboardState) -> list[Route]:
    return [
        *action_routes(state),
        *event_routes(state),
        *session_ask_routes(state),
        *board_routes(state),
        *_api_routes(state),
        *_app_routes(),
        *ask_routes(state),
        *steps_routes(state),
        *board_worker_routes(state),
    ]


__all__ = ["DASHBOARD_HEADER", "DASHBOARD_HEADER_VALUE", "DashboardState", "register_dashboard_routes"]
