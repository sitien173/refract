"""Local usage analytics from retained jobs and their attempts."""

from __future__ import annotations

from datetime import UTC, datetime, timedelta
from typing import Any

from refract.api.http.repos import REMOVED_WORKTREES_GROUP, RepoMap
from refract.models import TERMINAL_STATES
from refract.store import attempts as attempt_rows

INPUT_INCLUDES_CACHE_COMPONENTS = {
    "codex": frozenset({"cache_read"}),
    "claude": frozenset({"cache_read", "cache_write"}),
    "pi": frozenset({"cache_read", "cache_write"}),
}
VALID_DAYS = frozenset({1, 7, 30, 365})
_BUCKET_SECONDS: dict[int, int] = {1: 3600, 7: 21600, 30: 86400, 365: 86400}
_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


def _utc_now() -> datetime:
    return datetime.now(UTC)


def _as_utc(value: datetime) -> datetime:
    return value.replace(tzinfo=UTC) if value.tzinfo is None else value.astimezone(UTC)


def _parse_utc(raw: str | None) -> datetime | None:
    if not raw:
        return None
    try:
        parsed = datetime.fromisoformat(raw)
    except ValueError:
        return None
    return _as_utc(parsed)


def _epoch_parts(value: datetime) -> tuple[int, int]:
    delta = value - _EPOCH
    return delta.days * 86400 + delta.seconds, delta.microseconds


def _bucket_start_s(epoch_s: int, bucket_s: int, offset_s: int) -> int:
    return ((epoch_s + offset_s) // bucket_s) * bucket_s - offset_s


def _bucket_starts(
    start_utc: datetime, end_utc: datetime, bucket_s: int, offset_s: int,
) -> list[int]:
    start_s, _ = _epoch_parts(start_utc)
    end_s, end_us = _epoch_parts(end_utc)
    current = _bucket_start_s(start_s, bucket_s, offset_s)
    starts: list[int] = []
    while current < end_s or (current == end_s and end_us > 0):
        starts.append(current)
        current += bucket_s
    return starts


def _bucket_index(
    timestamp: datetime | None,
    start_utc: datetime,
    end_utc: datetime,
    first_bucket_s: int,
    bucket_s: int,
    offset_s: int,
) -> int | None:
    if timestamp is None or not (start_utc <= timestamp < end_utc):
        return None
    epoch_s, _ = _epoch_parts(timestamp)
    return (_bucket_start_s(epoch_s, bucket_s, offset_s) - first_bucket_s) // bucket_s


def _strip_provider_prefix(raw: str) -> str:
    """Drop a leading provider prefix (`provider/model` -> `model`)."""
    return raw.rpartition("/")[2] or raw


def _uncached_input(backend: str, raw_input: int, cache_read: int, cache_write: int) -> int:
    included_components = INPUT_INCLUDES_CACHE_COMPONENTS.get(backend, frozenset())
    included_cache = (cache_read if "cache_read" in included_components else 0) + (
        cache_write if "cache_write" in included_components else 0
    )
    return max(0, raw_input - included_cache)


_TERMINAL = tuple(sorted(TERMINAL_STATES))
# SQLite selects bare columns (target, model, backend) from the row that achieves the single MAX(a.seq).
_ROWS = (
    "SELECT job_id, finished_at, profile, agent, state, failure_kind,"
    " target, model, duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write,"
    " backend, attempt_count, fallback_count, owner"
    " FROM ("
    " SELECT j.id AS job_id, COALESCE(j.finished_at, j.updated_at) AS finished_at,"
    " j.profile, j.agent, j.state, j.failure_kind,"
    " COALESCE(a.target, '') AS target, a.model AS model,"
    " SUM(a.duration_ms) AS duration_ms, SUM(a.tok_input) AS tok_input,"
    " SUM(a.tok_output) AS tok_output, SUM(a.tok_cache_read) AS tok_cache_read,"
    " SUM(a.tok_cache_write) AS tok_cache_write,"
    " COALESCE(a.backend, '') AS backend, COUNT(a.id) AS attempt_count,"
    " SUM(CASE WHEN a.reason='fallback' THEN 1 ELSE 0 END) AS fallback_count,"
    " MAX(a.seq) AS _max_seq, j.owner AS owner"
    " FROM jobs j LEFT JOIN attempts a ON a.job_id=j.id"
    f" WHERE j.state IN ({','.join('?' for _ in _TERMINAL)})"
    " AND COALESCE(j.finished_at, j.updated_at) >= ?"
    " GROUP BY j.id"
    ") ORDER BY finished_at, job_id"
)
_ATTEMPT_ROWS = (
    "SELECT a.reason, a.backend, a.model, a.started_at, a.finished_at, a.duration_ms,"
    " a.tok_input, a.tok_output, a.tok_cache_read, a.tok_cache_write,"
    " COALESCE(p.root, '') AS project_root, COALESCE(a.target, '') AS target, a.new_session"
    " FROM attempts a"
    " LEFT JOIN jobs j ON j.id = a.job_id"
    " LEFT JOIN projects p ON p.id = j.project_id"
    " WHERE ((a.started_at >= ? AND a.started_at < ?)"
    " OR (a.finished_at >= ? AND a.finished_at < ?))"
    " AND COALESCE(j.owner, 'daemon') != 'host'"
)


def _project_duration_key(project_root: str, repos: RepoMap | None) -> str:
    if not project_root:
        return "unknown"
    info = repos.lookup(project_root) if repos is not None else None
    if info is None:
        return project_root
    if info.removed or info.repo_root == REMOVED_WORKTREES_GROUP:
        return REMOVED_WORKTREES_GROUP
    return info.repo_root or project_root


def _build_series(
    connection: Any,
    records: list[dict[str, Any]],
    start: datetime,
    end: datetime,
    days: int,
    tz_offset_minutes: int,
    *,
    repos: RepoMap | None = None,
) -> tuple[int, list[dict[str, Any]]]:
    bucket_s = _BUCKET_SECONDS[days]
    offset_s = tz_offset_minutes * 60
    start_utc = _as_utc(start)
    end_utc = _as_utc(end)
    starts = _bucket_starts(start_utc, end_utc, bucket_s, offset_s)
    first_bucket_s = starts[0]
    count = len(starts)

    jobs_by_state: list[dict[str, int]] = [{} for _ in range(count)]
    target_outcomes: list[dict[str, list[int]]] = [{} for _ in range(count)]
    project_durations: list[dict[str, list[int]]] = [{} for _ in range(count)]
    model_tokens: list[dict[str, list[int]]] = [{} for _ in range(count)]
    reasons: list[dict[str, int]] = [{} for _ in range(count)]
    new_by_target: list[dict[str, int]] = [{} for _ in range(count)]
    new_unknown = [0] * count

    for row in records:
        index = _bucket_index(
            _parse_utc(row["finished_at"]), start_utc, end_utc, first_bucket_s, bucket_s, offset_s,
        )
        if index is None:
            continue
        state = row["state"]
        state_counts = jobs_by_state[index]
        state_counts[state] = state_counts.get(state, 0) + 1
        if state in {"succeeded", "failed"}:
            target = row["target"] or "unknown"
            outcome = target_outcomes[index].setdefault(target, [0, 0])
            if state == "succeeded":
                outcome[0] += 1
            outcome[1] += 1

    sql_start = (start_utc - timedelta(days=1)).date().isoformat()
    sql_end = (end_utc + timedelta(days=2)).date().isoformat()
    for (
        reason, backend, model, started_at, finished_at, duration_ms,
        tok_input, tok_output, tok_cache_read, tok_cache_write, project_root, target, new_session,
    ) in connection.execute(_ATTEMPT_ROWS, (sql_start, sql_end, sql_start, sql_end)):
        start_idx = _bucket_index(
            _parse_utc(started_at), start_utc, end_utc, first_bucket_s, bucket_s, offset_s,
        )
        if start_idx is not None:
            reason_counts = reasons[start_idx]
            reason_counts[reason] = reason_counts.get(reason, 0) + 1
            if new_session is None:
                new_unknown[start_idx] += 1
            elif new_session == 1:
                new_by_target[start_idx][target] = new_by_target[start_idx].get(target, 0) + 1

        finish_idx = _bucket_index(
            _parse_utc(finished_at), start_utc, end_utc, first_bucket_s, bucket_s, offset_s,
        )
        if finish_idx is None:
            continue

        if duration_ms is not None:
            project_key = _project_duration_key(project_root, repos)
            duration_acc = project_durations[finish_idx].setdefault(project_key, [0, 0])
            duration_acc[0] += duration_ms
            duration_acc[1] += 1

        if (
            tok_input is not None
            or tok_output is not None
            or tok_cache_read is not None
            or tok_cache_write is not None
        ):
            raw_input = tok_input or 0
            output = tok_output or 0
            cache_read = tok_cache_read or 0
            cache_write = tok_cache_write or 0
            uncached = _uncached_input(backend or "", raw_input, cache_read, cache_write)
            total = uncached + cache_read + cache_write + output
            model_key = _strip_provider_prefix(model or "") or "unassigned"
            token_acc = model_tokens[finish_idx].setdefault(model_key, [0, 0, 0])
            token_acc[0] += total
            token_acc[1] += uncached
            token_acc[2] += cache_read

    series: list[dict[str, Any]] = []
    for idx, start_s in enumerate(starts):
        success_rate = {
            target_key: ok / total
            for target_key, (ok, total) in target_outcomes[idx].items()
        }
        mean_duration = {
            project_key: total_ms / samples
            for project_key, (total_ms, samples) in project_durations[idx].items()
        }
        tokens_map: dict[str, dict[str, int | float | None]] = {}
        for model_key, (total, uncached, cache_read) in model_tokens[idx].items():
            denom = uncached + cache_read
            tokens_map[model_key] = {
                "total": total,
                "cache_hit_ratio": cache_read / denom if denom else None,
            }
        series.append({
            "start_s": start_s,
            "jobs_finished_by_state": jobs_by_state[idx],
            "success_rate_by_target": success_rate,
            "mean_attempt_duration_ms_by_project": mean_duration,
            "tokens_by_model": tokens_map,
            "attempts_by_reason": reasons[idx],
            "new_sessions_by_target": new_by_target[idx],
            "new_sessions_unknown": new_unknown[idx],
        })
    return bucket_s, series


def _new_sessions(connection: Any, start: datetime, end: datetime, repos: RepoMap | None) -> dict[str, Any]:
    """Count attempts started in `[start, end)` that opened a new backend session; NULL rows are unknown."""
    total = unknown = 0
    by_target: dict[tuple[str, str], int] = {}
    by_agent: dict[str, int] = {}
    by_project: dict[str, int] = {}
    for row in attempt_rows.new_session_rows(connection, start.isoformat(), end.isoformat()):
        if row["new_session"] is None:
            unknown += 1
            continue
        total += 1
        key = (row["target"] or "", row["backend"] or "")
        by_target[key] = by_target.get(key, 0) + 1
        agent = row["agent"]
        by_agent[agent] = by_agent.get(agent, 0) + 1
        project = _project_duration_key(row["project_root"], repos)
        by_project[project] = by_project.get(project, 0) + 1
    ordered = sorted(by_target.items(), key=lambda item: (-item[1], item[0][0], item[0][1]))
    return {
        "total": total,
        "unknown_attempts": unknown,
        "by_target": [{"target": target, "backend": backend, "sessions": sessions}
                      for (target, backend), sessions in ordered],
        "by_agent": by_agent,
        "by_project": by_project,
    }


def get_stats(
    database: Any,
    days: int = 7,
    tz_offset_minutes: int = 0,
    *,
    now: datetime | None = None,
    repos: RepoMap | None = None,
) -> dict[str, Any]:
    """Aggregate retained jobs for one rolling window."""
    if isinstance(days, bool) or days not in VALID_DAYS:
        raise ValueError("days must be one of 1, 7, 30, or 365")
    if (isinstance(tz_offset_minutes, bool) or not isinstance(tz_offset_minutes, int)
            or not -1440 <= tz_offset_minutes <= 1440):
        raise ValueError("tz_offset_minutes must be an integer between -1440 and 1440")
    end = now or _utc_now()
    start = end - timedelta(days=days)
    connection = database._connection
    records = [dict(row) for row in connection.execute(_ROWS, (*_TERMINAL, start.isoformat()))]
    by_reason = attempt_rows.counts_by_reason(connection, start.isoformat())
    by_agent: dict[str, dict[str, int]] = {}
    by_state: dict[str, int] = {}
    breakdown: dict[tuple[str, str, str, str], int] = {}
    daily: dict[str, dict[str, int]] = {}
    skipped = retries = 0
    unknown_attempts = unknown_skipped_targets = 0
    total_duration = succeeded = failures = 0
    by_backend: dict[str, dict[str, int]] = {}
    by_model: dict[str, dict[str, int]] = {}
    by_target: dict[str, dict[str, int]] = {}
    total_tokens: dict[str, int] = {
        "input": 0, "uncached_input": 0, "output": 0,
        "cache_read": 0, "cache_write": 0, "jobs": 0,
    }

    def token_accumulator(mapping: dict[str, dict[str, int]], key: str) -> dict[str, int]:
        return mapping.setdefault(key, {"input": 0, "uncached_input": 0, "output": 0,
                                        "cache_read": 0, "cache_write": 0, "jobs": 0})

    for row in records:
        state = row["state"]
        agent = row["agent"]
        by_agent.setdefault(agent, {})[state] = by_agent.setdefault(agent, {}).get(state, 0) + 1
        by_state[state] = by_state.get(state, 0) + 1
        key = (row["profile"] or "unknown", agent, row["target"] or "unknown", state)
        breakdown[key] = breakdown.get(key, 0) + 1
        total_duration += row["duration_ms"] or 0
        if state == "succeeded":
            succeeded += 1
        elif state == "failed":
            failures += 1
        local = datetime.fromisoformat(row["finished_at"]) + timedelta(minutes=tz_offset_minutes)
        day = local.date().isoformat()
        if state in {"succeeded", "failed"}:
            daily.setdefault(day, {"succeeded": 0, "failed": 0})
            daily[day][state] += 1
        if row["owner"] == "host":
            # A host job counts as a job; it has no routing, failover, or token data.
            continue
        if state == "succeeded":
            if row["attempt_count"] == 0:
                unknown_skipped_targets += 1
                unknown_attempts += 1
            else:
                skipped += int(row["fallback_count"] > 0)
                retries += int(row["attempt_count"] > 1)

        raw_input = row["tok_input"] or 0
        cache_read = row["tok_cache_read"] or 0
        cache_write = row["tok_cache_write"] or 0
        uncached = _uncached_input(row["backend"], raw_input, cache_read, cache_write)
        values = {"input": raw_input, "uncached_input": uncached, "output": row["tok_output"] or 0,
                  "cache_read": cache_read, "cache_write": cache_write}
        label = _strip_provider_prefix(row["model"] or "") or "unassigned"
        dimensions = ((by_backend, row["backend"] or "unassigned"),
                      (by_model, label),
                      (by_target, row["target"] or "unassigned"))
        for mapping, key in dimensions:
            totals = token_accumulator(mapping, key)
            for name, value in values.items():
                totals[name] += value
            totals["jobs"] += 1
        for name, value in values.items():
            total_tokens[name] += value
        total_tokens["jobs"] += 1

    def with_cache_ratio(item: dict[str, int]) -> dict[str, int | float]:
        denom = item["uncached_input"] + item["cache_read"]
        return {**item, "cache_hit_ratio": item["cache_read"] / denom if denom else 0.0}

    def add_cache_ratio(values: dict[str, dict[str, int]]) -> dict[str, dict[str, int | float]]:
        return {key: with_cache_ratio(item) for key, item in values.items()}

    bucket_s, series = _build_series(
        connection, records, start, end, days, tz_offset_minutes, repos=repos,
    )

    new_sessions = _new_sessions(connection, start, end, repos)

    return {
        "days": days,
        "bucket_s": bucket_s,
        "series": series,
        "work_delegated": {"by_agent": by_agent, "by_state": by_state,
            "breakdown": [{"profile": profile, "agent": agent, "target": target, "state": state, "jobs": jobs}
                          for (profile, agent, target, state), jobs in sorted(breakdown.items())],
            "worker_hours": total_duration / 3_600_000,
            "success_rate": succeeded / (succeeded + failures) if succeeded + failures else 0.0,
            "daily": dict(sorted(daily.items()))},
        "failover_saves": {"skipped_targets": skipped, "retries": retries,
                            "attempts_by_reason": by_reason,
                            "unknown_skipped_targets": unknown_skipped_targets,
                            "unknown_attempts": unknown_attempts},
        "new_sessions": new_sessions,
        "tokens": {"total": with_cache_ratio(total_tokens),
                   "by_backend": add_cache_ratio(by_backend), "by_model": add_cache_ratio(by_model),
                   "by_target": add_cache_ratio(by_target)},
    }
