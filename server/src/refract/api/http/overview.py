"""Live operational overview for the dashboard home view."""

from __future__ import annotations

from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from typing import Any

from refract.api.http.repos import REMOVED_WORKTREES_GROUP, RepoInfo, RepoMap
from refract.api.mcp.listing import steps_summary

_FAILURE_WINDOW = timedelta(hours=24)
_FAILURE_LIMIT = 10


def _utc_now() -> datetime:
    return datetime.now(UTC)


def _deadline_at(attempt_started_at: str | None, timeout_s: int) -> str | None:
    if timeout_s <= 0 or attempt_started_at is None:
        return None
    try:
        started = datetime.fromisoformat(attempt_started_at)
    except ValueError:
        return None
    if started.tzinfo is None:
        started = started.replace(tzinfo=UTC)
    return (started.astimezone(UTC) + timedelta(seconds=timeout_s)).isoformat()


def _pending_question(ask_registry: Any, job_id: str, now: datetime) -> dict[str, str | None] | None:
    """The job's open question with `expires_at`, the UTC time it expires, or None when the registry holds no deadline."""
    if ask_registry is None:
        return None
    pending = ask_registry.get_pending(job_id)
    if pending is None:
        return None
    expires_in_s = getattr(pending, "expires_in_s", None)
    expires_at = None if expires_in_s is None else (now + timedelta(seconds=expires_in_s)).isoformat()
    return {"question_id": pending.question_id, "text": pending.text, "expires_at": expires_at}


def _repo_info(repos: RepoMap | None, root: str | None) -> tuple[RepoInfo | None, bool]:
    """Return cached repository info for `root` and whether a non-empty root is unmapped."""
    if repos is None or not root:
        return None, False
    info = repos.lookup(root)
    return info, info is None


def _main_repo_root(info: RepoInfo | None) -> str | None:
    if info is None or info.repo_root == REMOVED_WORKTREES_GROUP:
        return None
    return info.repo_root


def _annotate_progress_branches(
    snapshots: list[dict[str, Any]],
    repos: RepoMap | None,
) -> tuple[list[dict[str, Any]], bool]:
    annotated: list[dict[str, Any]] = []
    unmapped = False
    for item in snapshots:
        info, missing = _repo_info(repos, item.get("repo_root"))
        unmapped = unmapped or missing
        annotated.append({
            **item,
            "branch": info.branch or None if info is not None else None,
            "main_repo_root": _main_repo_root(info),
        })
    return annotated, unmapped


def get_overview(
    database: Any,
    ask_registry: Any,
    *,
    now: datetime | None = None,
    progress_board: Any = None,
    repos: RepoMap | None = None,
    on_unmapped: Callable[[], None] | None = None,
) -> dict[str, Any]:
    """Build the live overview snapshot: active jobs, counts, and 24-hour failures."""
    current = now or _utc_now()
    if current.tzinfo is None:
        current = current.replace(tzinfo=UTC)
    else:
        current = current.astimezone(UTC)
    since = (current - _FAILURE_WINDOW).isoformat()
    active_rows = database.active_overview_jobs()
    failure_count, failure_rows = database.recent_failures(since, limit=_FAILURE_LIMIT)

    running = 0
    queued = 0
    active: list[dict[str, Any]] = []
    unmapped = False
    for row in active_rows:
        state = row["state"]
        if state == "running":
            running += 1
        elif state == "queued":
            queued += 1
        timeout_s = row["timeout_s"]
        info, missing = _repo_info(repos, row["project_root"])
        unmapped = unmapped or missing
        active.append({
            "id": row["id"],
            "state": state,
            "agent": row["agent"],
            "title": row.get("title"),
            "profile": row["profile"],
            "target": row["target"],
            "effective_reasoning": row["effective_reasoning"],
            "project_root": row["project_root"],
            "repo_root": _main_repo_root(info),
            "branch": info.branch or None if info is not None else None,
            "created_at": row["created_at"],
            "started_at": row["started_at"],
            "attempt_seq": row["attempt_seq"],
            "attempt_started_at": row["attempt_started_at"],
            "timeout_s": timeout_s,
            "deadline_at": _deadline_at(row["attempt_started_at"], timeout_s),
            "steps": steps_summary(row["steps"]),
            "pending_question": _pending_question(ask_registry, row["id"], current),
        })

    failures: list[dict[str, Any]] = []
    for row in failure_rows:
        project_root = row.get("project_root") or None
        info, missing = _repo_info(repos, project_root)
        unmapped = unmapped or missing
        failures.append({
            "id": row["id"],
            "agent": row["agent"],
            "target": row["target"],
            "failure_kind": row["failure_kind"],
            "title": row.get("title"),
            "error_head": row.get("error_head"),
            "finished_at": row["finished_at"],
            "project_root": project_root,
            "repo_root": _main_repo_root(info),
        })

    snapshots = (
        progress_board.snapshots(now=current.timestamp())
        if progress_board is not None
        else []
    )
    coordinator_progress, progress_unmapped = _annotate_progress_branches(snapshots, repos)
    if (unmapped or progress_unmapped) and on_unmapped is not None:
        on_unmapped()
    return {
        "now": current.isoformat(),
        "counts": {"running": running, "queued": queued},
        "active": active,
        "coordinator_progress": coordinator_progress,
        "recent_failures": {
            "since": since,
            "count": failure_count,
            "jobs": failures,
        },
    }
