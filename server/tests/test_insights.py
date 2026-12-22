import sqlite3
from datetime import UTC, datetime, timedelta
from itertools import pairwise
from types import SimpleNamespace

import pytest

from refract.api.http.insights import _ROWS, _TERMINAL, get_stats
from refract.store.schema import DDL

_METRIC_COLUMNS = (
    "job_id", "finished_at", "agent", "target", "backend", "model", "state", "failure_kind", "duration_ms",
    "tok_input", "tok_output", "tok_cache_read", "tok_cache_write", "attempts", "skipped_targets", "retry_of",
)


def _connect():
    connection = sqlite3.connect(":memory:")
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA foreign_keys=ON")
    connection.executescript(DDL)
    connection.execute("INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')")
    return connection


def _add_job(connection, row, profile=""):
    """Insert one terminal job and its attempt rows; totals sit on the last attempt, as the runtime reports them."""
    r = dict(zip(_METRIC_COLUMNS, row))
    connection.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, from_job, state, failure_kind, plan_json,"
        " created_at, finished_at, updated_at) VALUES (?, 'p', ?, ?, 's', ?, ?, ?, '{}', ?, ?, ?)",
        (r["job_id"], r["agent"], profile, r["retry_of"], r["state"], r["failure_kind"], r["finished_at"],
         r["finished_at"], r["finished_at"]),
    )
    count = r["attempts"] if r["attempts"] is not None else 0
    for seq in range(1, count + 1):
        last = seq == count
        reason = "fallback" if last and r["skipped_targets"] else "initial" if seq == 1 else "retry"
        totals = last and (r["duration_ms"], r["tok_input"], r["tok_output"], r["tok_cache_read"], r["tok_cache_write"])
        connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at, duration_ms,"
            " tok_input, tok_output, tok_cache_read, tok_cache_write) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (r["job_id"], seq, reason, r["target"], r["backend"], r["model"],
             r["state"] if last else "failed", r["finished_at"], *(totals or (None,) * 5)),
        )


def _add_jobs(connection, rows):
    for row in rows:
        _add_job(connection, row)


@pytest.fixture
def metrics_db():
    connection = _connect()
    rows = [
        ("bad", "2026-01-01T23:30:00+00:00", "worker", "a", "claude", "priced", "failed", None, 3600000, 100, 20, 0, 0, 1, 0, ""),
        ("ok", "2026-01-02T00:30:00+00:00", "worker", "a", "codex", "priced", "succeeded", None, 1800000, 100, 10, 40, 5, 2, 1, "bad"),
        ("other", "2026-01-02T00:30:00+00:00", "review", "", "pi", "unpriced", "succeeded", None, 600000, 50, 5, 10, 0, None, None, ""),
    ]
    _add_jobs(connection, rows)
    yield SimpleNamespace(_connection=connection)
    connection.close()


def test_stats_aggregates_work_failover_tokens_and_normalizes_codex(metrics_db):
    result = get_stats(metrics_db, 7, 0, now=datetime(2026, 1, 3, tzinfo=UTC))
    work = result["work_delegated"]
    assert work["by_agent"] == {"worker": {"failed": 1, "succeeded": 1}, "review": {"succeeded": 1}}
    assert work["by_state"] == {"failed": 1, "succeeded": 2}
    assert work["worker_hours"] == pytest.approx(1.5)  # the job without attempt rows carries no duration
    assert work["success_rate"] == pytest.approx(2 / 3)
    assert result["failover_saves"] == {
        "skipped_targets": 1, "retries": 1,
        "unknown_skipped_targets": 1, "unknown_attempts": 1,
        "attempts_by_reason": {"fallback": 1, "initial": 2},
    }
    codex = result["tokens"]["by_backend"]["codex"]
    assert (codex["uncached_input"], codex["cache_read"], codex["cache_hit_ratio"]) == (60, 40, .4)
    assert "unassigned" in result["tokens"]["by_target"]
    assert "estimated_cost" not in result
    assert "currency" not in result


def test_stats_normalizes_backend_input_with_cache_components(metrics_db):
    _add_jobs(
        metrics_db._connection,
        [
            ("claude-cache", "2026-01-02T00:30:00+00:00", "review", "a", "claude",
             "unpriced", "succeeded", None, 0, 150, 0, 20, 30, 1, 0, ""),
            ("pi-cache", "2026-01-02T00:30:00+00:00", "review", "a", "pi",
             "unpriced", "succeeded", None, 0, 105, 0, 10, 5, 1, 0, ""),
            ("agy-cache", "2026-01-02T00:30:00+00:00", "review", "a", "agy",
             "unpriced", "succeeded", None, 0, 50, 0, 10, 5, 1, 0, ""),
        ],
    )
    result = get_stats(
        metrics_db, 7, 0,
        now=datetime(2026, 1, 3, tzinfo=UTC),
    )
    by_backend = result["tokens"]["by_backend"]
    assert (by_backend["claude"]["input"], by_backend["claude"]["uncached_input"]) == (250, 200)
    assert (by_backend["pi"]["input"], by_backend["pi"]["uncached_input"]) == (105, 90)  # the job without attempts adds none
    assert (by_backend["agy"]["input"], by_backend["agy"]["uncached_input"]) == (50, 50)
    assert (by_backend["codex"]["input"], by_backend["codex"]["uncached_input"]) == (100, 60)


def test_stats_timezone_offsets_produce_exact_daily_buckets(metrics_db):
    now = datetime(2026, 1, 3, tzinfo=UTC)
    utc = get_stats(metrics_db, 7, 0, now=now)["work_delegated"]["daily"]
    ahead = get_stats(metrics_db, 7, 120, now=now)["work_delegated"]["daily"]
    behind = get_stats(metrics_db, 7, -60, now=now)["work_delegated"]["daily"]
    assert utc == {"2026-01-01": {"succeeded": 0, "failed": 1},
                   "2026-01-02": {"succeeded": 2, "failed": 0}}
    assert ahead == {"2026-01-02": {"succeeded": 2, "failed": 1}}
    assert behind == {"2026-01-01": {"succeeded": 2, "failed": 1}}


def test_retry_after_failed_job_outside_window_counts_as_failover_save(metrics_db):
    metrics_db._connection.execute("DELETE FROM jobs")
    _add_job(
        metrics_db._connection,
        ("old-failure", "2025-12-30T00:00:00+00:00", "worker", "a", "codex",
         "priced", "failed", None, 0, 0, 0, 0, 0, 1, 0, ""),
    )
    _add_job(
        metrics_db._connection,
        ("recent-retry", "2026-01-02T00:00:00+00:00", "worker", "a", "codex",
         "priced", "succeeded", None, 0, 0, 0, 0, 0, 1, 0, "old-failure"),
    )
    result = get_stats(
        metrics_db, 1,
        now=datetime(2026, 1, 2, 12, tzinfo=UTC),
    )
    assert "retries_after_failure" not in result["failover_saves"]
    assert result["failover_saves"]["attempts_by_reason"] == {"initial": 1}


def test_stats_rejects_timezone_offset_outside_supported_range(metrics_db):
    with pytest.raises(ValueError, match="tz_offset_minutes must be an integer between -1440 and 1440"):
        get_stats(metrics_db, 7, 999999999999)


def test_stats_window_includes_just_inside_and_excludes_just_outside(metrics_db):
    now = datetime(2026, 1, 10, 12, tzinfo=UTC)
    _add_jobs(
        metrics_db._connection,
        [
            ("inside", (now - timedelta(days=7) + timedelta(microseconds=1)).isoformat(),
             "workflow", "t", "codex", "model", "succeeded", None, 0, 0, 0, 0, 0, 1, 0, ""),
            ("outside", (now - timedelta(days=7) - timedelta(microseconds=1)).isoformat(),
             "workflow", "t", "codex", "model", "succeeded", None, 0, 0, 0, 0, 0, 1, 0, ""),
        ],
    )
    result = get_stats(metrics_db, 7, now=now)
    assert result["work_delegated"]["by_state"]["succeeded"] == 1


def test_stats_zero_success_and_failure_count_has_zero_success_rate(metrics_db):
    metrics_db._connection.execute("DELETE FROM jobs")
    _add_jobs(
        metrics_db._connection,
        [(name, "2026-01-02T00:00:00+00:00", "workflow", "t", "codex", "model",
          state, None, 0, 0, 0, 0, 0, 1, 0, "")
         for name, state in (("cancelled", "cancelled"), ("interrupted", "interrupted"))],
    )
    result = get_stats(
        metrics_db, 7,
        now=datetime(2026, 1, 3, tzinfo=UTC),
    )
    assert result["work_delegated"]["success_rate"] == 0.0
    assert result["work_delegated"]["daily"] == {}


def _insert_models(metrics_db, *models):
    metrics_db._connection.execute("DELETE FROM jobs")
    _add_jobs(
        metrics_db._connection,
        [(f"job-{index}", "2026-01-02T00:30:00+00:00", "workflow", "a", "codex", model,
          "succeeded", None, 0, 100, 10, 0, 0, 1, 0, "")
         for index, model in enumerate(models)],
    )


def test_stats_merges_provider_prefixed_models_in_tokens(metrics_db):
    _insert_models(metrics_db, "gpt-6-luna", "openai-codex/gpt-6-luna")
    result = get_stats(metrics_db, 7, now=datetime(2026, 1, 3, tzinfo=UTC))
    by_model = result["tokens"]["by_model"]
    assert list(by_model) == ["gpt-6-luna"]
    assert (by_model["gpt-6-luna"]["input"], by_model["gpt-6-luna"]["jobs"]) == (200, 2)


def test_stats_labels_empty_backend_and_model_as_unassigned(metrics_db):
    _add_job(
        metrics_db._connection,
        ("unassigned", "2026-01-02T00:30:00+00:00", "workflow", "", "", "",
         "succeeded", None, 0, 100, 0, 0, 0, 1, 0, ""),
    )
    result = get_stats(
        metrics_db, 7, now=datetime(2026, 1, 3, tzinfo=UTC),
    )
    # the fixture job without attempt rows is unassigned too
    assert result["tokens"]["by_backend"]["unassigned"]["jobs"] == 2
    assert result["tokens"]["by_model"]["unassigned"]["jobs"] == 2


@pytest.mark.parametrize("days", [2, 0, 366])
def test_stats_rejects_unsupported_days(metrics_db, days):
    with pytest.raises(ValueError, match="days must"):
        get_stats(metrics_db, days)


def test_stats_rejects_non_integer_timezone_offset(metrics_db):
    with pytest.raises(ValueError, match="tz_offset_minutes"):
        get_stats(metrics_db, 7, "x")


@pytest.fixture
def breakdown_db():
    connection = _connect()
    rows = [
        ("b1", "balanced", "review", "t2", "failed"),
        ("b2", "balanced", "worker", "t1", "succeeded"),
        ("b3", "balanced", "worker", "t1", "succeeded"),
        ("b4", "balanced", "worker", "t1", "failed"),
        ("a1", "alpha", "review", "t1", "succeeded"),
        ("u1", "", "worker", "", "succeeded"),
    ]
    for job_id, profile, agent, target, state in rows:
        _add_job(connection, (job_id, "2026-01-02T00:30:00+00:00", agent, target, "claude", "m", state,
                              None, None, None, None, None, None, 1, 0, ""), profile)
    _add_job(connection, ("old", "2025-01-01T00:00:00+00:00", "review", "t1", "claude", "m", "succeeded",
                          None, None, None, None, None, None, 1, 0, ""), "alpha")
    yield SimpleNamespace(_connection=connection)
    connection.close()


def test_breakdown_counts_rows_sorted_with_unknown_fallbacks(breakdown_db):
    result = get_stats(breakdown_db, 7, 0, now=datetime(2026, 1, 3, tzinfo=UTC))
    assert result["work_delegated"]["breakdown"] == [
        {"profile": "alpha", "agent": "review", "target": "t1", "state": "succeeded", "jobs": 1},
        {"profile": "balanced", "agent": "review", "target": "t2", "state": "failed", "jobs": 1},
        {"profile": "balanced", "agent": "worker", "target": "t1", "state": "failed", "jobs": 1},
        {"profile": "balanced", "agent": "worker", "target": "t1", "state": "succeeded", "jobs": 2},
        {"profile": "unknown", "agent": "worker", "target": "unknown", "state": "succeeded", "jobs": 1},
    ]


def test_breakdown_leaves_by_agent_and_by_state_unchanged(breakdown_db):
    work = get_stats(breakdown_db, 7, 0, now=datetime(2026, 1, 3, tzinfo=UTC))["work_delegated"]
    assert work["by_agent"] == {
        "worker": {"failed": 1, "succeeded": 3},
        "review": {"failed": 1, "succeeded": 1},
    }
    assert work["by_state"] == {"failed": 2, "succeeded": 4}


def test_breakdown_is_empty_without_jobs_in_window(breakdown_db):
    result = get_stats(breakdown_db, 1, 0, now=datetime(2026, 3, 1, tzinfo=UTC))
    assert result["work_delegated"]["breakdown"] == []


def test_stats_query_uses_stats_index_and_handles_zero_and_multiple_attempts(metrics_db):
    conn = metrics_db._connection
    start = "2026-01-01T00:00:00+00:00"
    plan = [row["detail"] for row in conn.execute(f"EXPLAIN QUERY PLAN {_ROWS}", (*_TERMINAL, start))]
    assert any("jobs_state_finished_idx" in step for step in plan), plan

    conn.execute("DELETE FROM jobs")
    conn.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json,"
        " created_at, finished_at, updated_at)"
        " VALUES ('zero-att', 'p', 'review', 'balanced', 's', 'succeeded', '{}',"
        " '2026-01-02T00:00:00+00:00', NULL, '2026-01-02T01:00:00+00:00')"
    )
    conn.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json,"
        " created_at, finished_at, updated_at)"
        " VALUES ('multi-att', 'p', 'worker', 'balanced', 's', 'succeeded', '{}',"
        " '2026-01-02T00:00:00+00:00', '2026-01-02T02:00:00+00:00', '2026-01-02T02:00:00+00:00')"
    )
    # Insert out of seq order to verify the latest seq determines target, backend, and model.
    conn.execute(
        "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at,"
        " duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write)"
        " VALUES ('multi-att', 3, 'fallback', 't3', 'pi', NULL, 'succeeded', '2026-01-02T02:00:00+00:00',"
        " 300, 30, 3, 2, 1)"
    )
    conn.execute(
        "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at,"
        " duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write)"
        " VALUES ('multi-att', 1, 'initial', 't1', 'claude', 'm1', 'failed', '2026-01-02T01:58:00+00:00',"
        " 100, 10, 1, 0, 0)"
    )
    conn.execute(
        "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, started_at,"
        " duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write)"
        " VALUES ('multi-att', 2, 'retry', 't2', 'codex', 'm2', 'failed', '2026-01-02T01:59:00+00:00',"
        " 200, 20, 2, 1, 0)"
    )

    rows = {row["job_id"]: dict(row) for row in conn.execute(_ROWS, (*_TERMINAL, start))}
    zero = rows["zero-att"]
    assert zero["attempt_count"] == 0
    assert zero["fallback_count"] == 0
    assert zero["backend"] == ""
    assert zero["target"] == ""
    assert zero["model"] is None
    assert zero["duration_ms"] is None
    assert zero["finished_at"] == "2026-01-02T01:00:00+00:00"

    multi = rows["multi-att"]
    assert multi["attempt_count"] == 3
    assert multi["fallback_count"] == 1
    assert multi["target"] == "t3"
    assert multi["backend"] == "pi"
    assert multi["model"] is None
    assert multi["duration_ms"] == 600
    assert (multi["tok_input"], multi["tok_output"], multi["tok_cache_read"], multi["tok_cache_write"]) == (60, 6, 3, 1)


def test_stats_tokens_total_equals_sum_of_by_backend_entries(metrics_db):
    _add_jobs(
        metrics_db._connection,
        [
            ("claude-cache", "2026-01-02T00:30:00+00:00", "review", "a", "claude",
             "unpriced", "succeeded", None, 0, 150, 30, 20, 30, 1, 0, ""),
            ("pi-cache", "2026-01-02T00:30:00+00:00", "review", "a", "pi",
             "unpriced", "succeeded", None, 0, 105, 15, 10, 5, 1, 0, ""),
            ("agy-cache", "2026-01-02T00:30:00+00:00", "review", "a", "agy",
             "unpriced", "succeeded", None, 0, 50, 10, 10, 5, 1, 0, ""),
        ],
    )
    result = get_stats(metrics_db, 7, 0, now=datetime(2026, 1, 3, tzinfo=UTC))
    tokens = result["tokens"]
    assert "total" in tokens
    by_backend = tokens["by_backend"]
    total = tokens["total"]
    expected_keys = {"input", "uncached_input", "output", "cache_read", "cache_write", "jobs", "cache_hit_ratio"}
    assert set(total.keys()) == expected_keys
    for key in ("input", "uncached_input", "output", "cache_read", "cache_write", "jobs"):
        assert total[key] == sum(entry[key] for entry in by_backend.values())
    assert total["cache_hit_ratio"] == pytest.approx(
        total["cache_read"] / (total["uncached_input"] + total["cache_read"])
    )


def test_stats_tokens_total_zero_when_empty_or_no_tokens(metrics_db):
    empty = get_stats(metrics_db, 1, 0, now=datetime(2026, 3, 1, tzinfo=UTC))
    assert "total" in empty["tokens"]
    assert empty["tokens"]["total"] == {
        "input": 0,
        "uncached_input": 0,
        "output": 0,
        "cache_read": 0,
        "cache_write": 0,
        "jobs": 0,
        "cache_hit_ratio": 0.0,
    }

    metrics_db._connection.execute("DELETE FROM jobs")
    _add_job(
        metrics_db._connection,
        ("no-tokens", "2026-01-02T00:00:00+00:00", "review", "a", "claude",
         "m", "succeeded", None, 0, None, None, None, None, 1, 0, ""),
    )
    zero_tokens = get_stats(metrics_db, 7, 0, now=datetime(2026, 1, 3, tzinfo=UTC))
    assert zero_tokens["tokens"]["total"] == {
        "input": 0,
        "uncached_input": 0,
        "output": 0,
        "cache_read": 0,
        "cache_write": 0,
        "jobs": 1,
        "cache_hit_ratio": 0.0,
    }


def _empty_db():
    return SimpleNamespace(_connection=_connect())


def _insert_job_row(
    connection: sqlite3.Connection,
    job_id: str,
    state: str,
    finished_at: str | None,
    *,
    updated_at: str | None = None,
    agent: str = "worker",
    profile: str = "balanced",
) -> None:
    stamp = updated_at or finished_at or "2026-01-01T00:00:00+00:00"
    connection.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json,"
        " created_at, finished_at, updated_at) VALUES (?, 'p', ?, ?, 's', ?, '{}', ?, ?, ?)",
        (job_id, agent, profile, state, stamp, finished_at, stamp),
    )


@pytest.mark.parametrize(
    ("days", "expected_bucket_s", "edge_count", "non_edge_count"),
    [
        (1, 3600, 24, 25),
        (7, 21600, 28, 29),
        (30, 86400, 30, 31),
        (365, 86400, 365, 366),
    ],
    ids=["1d", "7d", "30d", "365d"],
)
def test_stats_series_bucket_size_count_and_empty_shape(
    days: int, expected_bucket_s: int, edge_count: int, non_edge_count: int,
) -> None:
    db = _empty_db()
    try:
        edge_now = datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC)
        on_edge = get_stats(db, days, 0, now=edge_now)
        assert on_edge["bucket_s"] == expected_bucket_s
        series = on_edge["series"]
        assert len(series) == edge_count
        starts = [entry["start_s"] for entry in series]
        assert starts == sorted(starts)
        assert all(
            later - earlier == expected_bucket_s
            for earlier, later in pairwise(starts)
        )
        assert starts[0] == int((edge_now - timedelta(days=days)).timestamp())
        assert starts[-1] == int(edge_now.timestamp()) - expected_bucket_s
        for entry in series:
            assert entry == {
                "start_s": entry["start_s"],
                "jobs_finished_by_state": {},
                "success_rate_by_target": {},
                "mean_attempt_duration_ms_by_project": {},
                "tokens_by_model": {},
                "attempts_by_reason": {},
                "new_sessions_by_target": {},
                "new_sessions_unknown": 0,
            }

        mid_now = datetime(2026, 1, 3, 0, 17, 42, tzinfo=UTC)
        off_edge = get_stats(db, days, 0, now=mid_now)
        assert off_edge["bucket_s"] == expected_bucket_s
        assert len(off_edge["series"]) == non_edge_count

        micro_now = datetime(2026, 1, 3, 0, 0, 0, 1, tzinfo=UTC)
        just_past_edge = get_stats(db, days, 0, now=micro_now)
        assert len(just_past_edge["series"]) == non_edge_count
    finally:
        db._connection.close()


@pytest.mark.parametrize(
    ("days", "tz_offset", "now", "expected_count", "expected_first_iso"),
    [
        # +345 (+05:45): 00:15Z is 06:00 local -> on both 1h and 6h edges.
        (1, 345, datetime(2026, 1, 3, 0, 15, 0, tzinfo=UTC), 24, "2026-01-02T00:15:00+00:00"),
        (7, 345, datetime(2026, 1, 3, 0, 15, 0, tzinfo=UTC), 28, "2025-12-27T00:15:00+00:00"),
        # +345 (+05:45): 00:00Z is 05:45 local -> not on edge; bucket starts at 23:15Z (05:00 local).
        (1, 345, datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC), 25, "2026-01-01T23:15:00+00:00"),
        # -210 (-03:30): 03:30Z is 00:00 local -> on 1d edge.
        (30, -210, datetime(2026, 1, 3, 3, 30, 0, tzinfo=UTC), 30, "2025-12-04T03:30:00+00:00"),
        # -210 (-03:30): 00:00Z is 20:30 local -> not on 1d edge; first bucket starts 03:30Z prior day.
        (30, -210, datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC), 31, "2025-12-03T03:30:00+00:00"),
        # Whole-hour +120 (+02:00): 22:00Z is 00:00 local -> on 1d edge.
        (30, 120, datetime(2026, 1, 2, 22, 0, 0, tzinfo=UTC), 30, "2025-12-03T22:00:00+00:00"),
        # UTC offset 0: 06:00Z is on 6h edge.
        (7, 0, datetime(2026, 1, 3, 6, 0, 0, tzinfo=UTC), 28, "2025-12-27T06:00:00+00:00"),
    ],
    ids=[
        "plus345-1d-edge",
        "plus345-7d-edge",
        "plus345-1d-mid",
        "minus210-30d-edge",
        "minus210-30d-mid",
        "plus120-30d-edge",
        "utc-7d-edge",
    ],
)
def test_stats_series_bucket_edges_respect_exact_timezone_offset(
    days: int, tz_offset: int, now: datetime, expected_count: int, expected_first_iso: str,
) -> None:
    db = _empty_db()
    try:
        result = get_stats(db, days, tz_offset, now=now)
        series = result["series"]
        bucket_s = result["bucket_s"]
        offset_s = tz_offset * 60
        assert len(series) == expected_count
        expected_first_s = int(datetime.fromisoformat(expected_first_iso).timestamp())
        assert series[0]["start_s"] == expected_first_s
        for entry in series:
            assert (entry["start_s"] + offset_s) % bucket_s == 0
    finally:
        db._connection.close()


def test_stats_series_bucket_and_window_boundaries() -> None:
    db = _empty_db()
    try:
        # With +345 (+05:45), 1h edges fall at :15 past each UTC hour.
        # Window: [2026-01-02T00:30:00Z, 2026-01-03T00:30:00Z) -> 25 buckets.
        # First bucket: 2026-01-02T00:15:00Z; second bucket: 2026-01-02T01:15:00Z;
        # Last bucket: 2026-01-03T00:15:00Z.
        now = datetime(2026, 1, 3, 0, 30, 0, tzinfo=UTC)
        start = now - timedelta(days=1)
        edge = datetime(2026, 1, 2, 1, 15, 0, tzinfo=UTC)
        conn = db._connection

        _insert_job_row(conn, "before-start", "succeeded", (start - timedelta(microseconds=1)).isoformat())
        _insert_job_row(conn, "at-start", "succeeded", start.isoformat())
        _insert_job_row(conn, "before-edge", "failed", (edge - timedelta(microseconds=1)).isoformat())
        _insert_job_row(conn, "at-edge", "cancelled", edge.isoformat())
        _insert_job_row(conn, "before-end", "interrupted", (now - timedelta(microseconds=1)).isoformat())
        _insert_job_row(conn, "at-end", "succeeded", now.isoformat())
        _insert_job_row(conn, "after-end", "succeeded", (now + timedelta(seconds=1)).isoformat())

        result = get_stats(db, 1, 345, now=now)
        by_start = {entry["start_s"]: entry["jobs_finished_by_state"] for entry in result["series"]}

        first_s = int(datetime(2026, 1, 2, 0, 15, 0, tzinfo=UTC).timestamp())
        second_s = int(edge.timestamp())
        last_s = int(datetime(2026, 1, 3, 0, 15, 0, tzinfo=UTC).timestamp())

        assert len(result["series"]) == 25
        assert by_start[first_s] == {"succeeded": 1, "failed": 1}
        assert by_start[second_s] == {"cancelled": 1}
        assert by_start[last_s] == {"interrupted": 1}
        assert sum(sum(counts.values()) for counts in by_start.values()) == 4
    finally:
        db._connection.close()


def _insert_attempt_row(
    connection: sqlite3.Connection,
    job_id: str,
    seq: int,
    *,
    reason: str = "initial",
    target: str = "primary",
    backend: str = "codex",
    model: str | None = "gpt-5",
    state: str = "succeeded",
    started_at: str,
    finished_at: str | None = None,
    duration_ms: int | None = None,
    tok_input: int | None = None,
    tok_output: int | None = None,
    tok_cache_read: int | None = None,
    tok_cache_write: int | None = None,
    new_session: int | None = None,
) -> None:
    connection.execute(
        "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state,"
        " started_at, finished_at, duration_ms, tok_input, tok_output, tok_cache_read,"
        " tok_cache_write, new_session) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        (
            job_id, seq, reason, target, backend, model, state, started_at,
            finished_at, duration_ms, tok_input, tok_output, tok_cache_read, tok_cache_write, new_session,
        ),
    )


def test_stats_series_failover_credits_per_attempt_tokens_and_duration() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        now = datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC)
        # Job with 2 attempts on 2 targets and 2 models (claude + codex).
        _insert_job_row(conn, "failover-job", "succeeded", "2026-01-02T12:20:00+00:00")
        _insert_attempt_row(
            conn, "failover-job", 1,
            reason="initial", target="t-claude", backend="claude",
            model="anthropic/claude-alpha", state="failed",
            started_at="2026-01-02T12:05:00+00:00",
            finished_at="2026-01-02T12:10:00+00:00",
            duration_ms=5000,
            tok_input=150, tok_output=30, tok_cache_read=20, tok_cache_write=30,
        )
        _insert_attempt_row(
            conn, "failover-job", 2,
            reason="fallback", target="t-codex", backend="codex",
            model="openai-codex/gpt-beta", state="succeeded",
            started_at="2026-01-02T12:12:00+00:00",
            finished_at="2026-01-02T12:20:00+00:00",
            duration_ms=15000,
            tok_input=100, tok_output=10, tok_cache_read=40, tok_cache_write=5,
        )

        result = get_stats(db, 1, 0, now=now)
        bucket_s_12 = int(datetime(2026, 1, 2, 12, 0, 0, tzinfo=UTC).timestamp())
        bucket = next(entry for entry in result["series"] if entry["start_s"] == bucket_s_12)

        assert bucket["jobs_finished_by_state"] == {"succeeded": 1}
        assert bucket["success_rate_by_target"] == {"t-codex": 1.0}
        assert "mean_attempt_duration_ms_by_target" not in bucket
        assert bucket["mean_attempt_duration_ms_by_project"] == {
            "/p": 10000.0,
        }
        assert bucket["tokens_by_model"]["claude-alpha"]["total"] == 180
        assert bucket["tokens_by_model"]["claude-alpha"]["cache_hit_ratio"] == pytest.approx(20 / 120)
        assert bucket["tokens_by_model"]["gpt-beta"]["total"] == 115
        assert bucket["tokens_by_model"]["gpt-beta"]["cache_hit_ratio"] == pytest.approx(0.4)
        assert bucket["attempts_by_reason"] == {"initial": 1, "fallback": 1}
    finally:
        db._connection.close()


def test_stats_series_success_rate_duration_tokens_and_reason_edge_cases() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        now = datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC)
        b10 = "2026-01-02T10:15:00+00:00"
        b11 = "2026-01-02T11:15:00+00:00"

        # Bucket 10:
        # 1. Target t1: 1 succeeded, 1 failed, 1 cancelled -> success_rate 0.5;
        #    duration_ms = 0 and 100 and None -> mean 50.0 (zero counts, null skipped).
        _insert_job_row(conn, "j-ok", "succeeded", b10)
        _insert_attempt_row(
            conn, "j-ok", 1, reason="initial", target="t1", backend="pi",
            model="openrouter/shared-model", state="succeeded",
            started_at=b10, finished_at=b10, duration_ms=0,
            tok_input=105, tok_output=15, tok_cache_read=10, tok_cache_write=5,
        )
        _insert_job_row(conn, "j-fail", "failed", b10)
        _insert_attempt_row(
            conn, "j-fail", 1, reason="retry", target="t1", backend="agy",
            model="shared-model", state="failed",
            started_at=b10, finished_at=b10, duration_ms=100,
            tok_input=50, tok_output=10, tok_cache_read=10, tok_cache_write=5,
        )
        _insert_job_row(conn, "j-cancel", "cancelled", b10)
        _insert_attempt_row(
            conn, "j-cancel", 1, reason="fresh_session", target="t1", backend="codex",
            model="ignored-no-tokens", state="cancelled",
            started_at=b10, finished_at=b10, duration_ms=None,
            tok_input=None, tok_output=None, tok_cache_read=None, tok_cache_write=None,
        )

        # 2. Target cancel-only: only cancelled/interrupted -> absent from success_rate_by_target;
        #    null duration -> does not contribute to mean_attempt_duration_ms_by_project;
        #    output-only tokens -> cache_hit_ratio is None.
        _insert_job_row(conn, "j-cancel-only", "cancelled", b10)
        _insert_attempt_row(
            conn, "j-cancel-only", 1, reason="initial", target="t-cancel-only", backend="codex",
            model="zero-denom-model", state="cancelled",
            started_at=b10, finished_at=b10, duration_ms=None,
            tok_input=0, tok_output=50, tok_cache_read=0, tok_cache_write=0,
        )
        _insert_job_row(conn, "j-int-only", "interrupted", b10)
        _insert_attempt_row(
            conn, "j-int-only", 1, reason="initial", target="t-cancel-only", backend="claude",
            model=None, state="interrupted",
            started_at=b10, finished_at=b10, duration_ms=None,
            tok_input=30, tok_output=10, tok_cache_read=0, tok_cache_write=30,
        )

        # 3. Job with no attempts and finished_at=NULL (uses updated_at) -> target "unknown".
        _insert_job_row(conn, "j-no-att", "succeeded", None, updated_at=b10)

        # 4. Attempt with empty model string merges into "unassigned", and empty target -> "unknown".
        _insert_job_row(conn, "j-empty-meta", "failed", b10)
        _insert_attempt_row(
            conn, "j-empty-meta", 1, reason="initial", target="", backend="agy",
            model="", state="failed",
            started_at=b10, finished_at=b10, duration_ms=0,
            tok_input=0, tok_output=20, tok_cache_read=0, tok_cache_write=0,
        )

        # 5. Running job with running attempt started in bucket 10 (no finished_at):
        #    counted in attempts_by_reason, excluded from jobs_finished_by_state / duration / tokens.
        _insert_job_row(conn, "j-running", "running", None, updated_at=b10)
        _insert_attempt_row(
            conn, "j-running", 1, reason="fallback", target="t-running", backend="codex",
            model="running-model", state="running",
            started_at=b10, finished_at=None, duration_ms=None,
        )

        # 6. Attempt that started in bucket 10 and finished in bucket 11:
        #    reason goes in bucket 10; duration and tokens go in bucket 11.
        _insert_job_row(conn, "j-cross-bucket", "succeeded", b11)
        _insert_attempt_row(
            conn, "j-cross-bucket", 1, reason="retry", target="t-cross", backend="codex",
            model="cross-model", state="succeeded",
            started_at=b10, finished_at=b11, duration_ms=420,
            tok_input=40, tok_output=5, tok_cache_read=10, tok_cache_write=0,
        )

        # 7. Attempt that started before window start and finished in bucket 11:
        #    excluded from attempts_by_reason; included in bucket 11 duration and tokens.
        _insert_job_row(conn, "j-pre-window", "succeeded", b11)
        _insert_attempt_row(
            conn, "j-pre-window", 1, reason="initial", target="t-pre", backend="codex",
            model="pre-model", state="succeeded",
            started_at="2026-01-01T23:55:00+00:00",
            finished_at=b11, duration_ms=800,
            tok_input=20, tok_output=5, tok_cache_read=0, tok_cache_write=0,
        )

        # 8. Attempt that started in bucket 11 and finished at/after window end:
        #    included in bucket 11 attempts_by_reason; excluded from duration and tokens.
        _insert_job_row(conn, "j-post-window", "succeeded", now.isoformat())
        _insert_attempt_row(
            conn, "j-post-window", 1, reason="fresh_session", target="t-post", backend="codex",
            model="post-model", state="succeeded",
            started_at=b11, finished_at=now.isoformat(), duration_ms=999,
            tok_input=100, tok_output=50, tok_cache_read=0, tok_cache_write=0,
        )

        result = get_stats(db, 1, 0, now=now)
        by_start = {entry["start_s"]: entry for entry in result["series"]}
        bucket_10 = by_start[int(datetime(2026, 1, 2, 10, 0, 0, tzinfo=UTC).timestamp())]
        bucket_11 = by_start[int(datetime(2026, 1, 2, 11, 0, 0, tzinfo=UTC).timestamp())]

        assert bucket_10["jobs_finished_by_state"] == {
            "succeeded": 2,
            "failed": 2,
            "cancelled": 2,
            "interrupted": 1,
        }
        assert bucket_10["success_rate_by_target"] == {
            "t1": 0.5,
            "unknown": 0.5,
        }
        assert "t-cancel-only" not in bucket_10["success_rate_by_target"]
        assert "t-running" not in bucket_10["success_rate_by_target"]

        assert "mean_attempt_duration_ms_by_target" not in bucket_10
        assert bucket_10["mean_attempt_duration_ms_by_project"] == {
            "/p": pytest.approx(100 / 3),
        }

        # shared-model merges pi (uncached=90, cr=10, cw=5, out=15 -> total=120)
        # and agy (uncached=50, cr=10, cw=5, out=10 -> total=75):
        # total=195, uncached=140, cr=20 -> ratio = 20 / 160 = 0.125.
        assert bucket_10["tokens_by_model"]["shared-model"]["total"] == 195
        assert bucket_10["tokens_by_model"]["shared-model"]["cache_hit_ratio"] == pytest.approx(0.125)
        assert bucket_10["tokens_by_model"]["zero-denom-model"] == {
            "total": 50,
            "cache_hit_ratio": None,
        }
        # unassigned merges claude (uncached=0, cr=0, cw=30, out=10 -> total=40)
        # and agy (uncached=0, cr=0, cw=0, out=20 -> total=20): total=60, ratio=None.
        assert bucket_10["tokens_by_model"]["unassigned"] == {
            "total": 60,
            "cache_hit_ratio": None,
        }
        assert "ignored-no-tokens" not in bucket_10["tokens_by_model"]
        assert "running-model" not in bucket_10["tokens_by_model"]

        assert bucket_10["attempts_by_reason"] == {
            "initial": 4,
            "retry": 2,
            "fresh_session": 1,
            "fallback": 1,
        }

        assert bucket_11["jobs_finished_by_state"] == {"succeeded": 2}
        assert bucket_11["success_rate_by_target"] == {"t-cross": 1.0, "t-pre": 1.0}
        assert "mean_attempt_duration_ms_by_target" not in bucket_11
        assert bucket_11["mean_attempt_duration_ms_by_project"] == {
            "/p": 610.0,
        }
        assert bucket_11["tokens_by_model"] == {
            "cross-model": {"total": 45, "cache_hit_ratio": pytest.approx(0.25)},
            "pre-model": {"total": 25, "cache_hit_ratio": 0.0},
        }
        assert bucket_11["attempts_by_reason"] == {"fresh_session": 1}
    finally:
        db._connection.close()


def test_stats_series_mean_attempt_duration_by_project_merges_worktrees_removed_and_cache_miss(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess

    from refract.api.http.repos import REMOVED_WORKTREES_GROUP, RepoInfo, RepoMap

    def fail_subprocess(*args: object, **kwargs: object) -> object:
        raise AssertionError("subprocess.run must never be called during get_stats")

    monkeypatch.setattr(subprocess, "run", fail_subprocess)

    db = _empty_db()
    try:
        conn = db._connection
        now = datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC)
        b10 = "2026-01-02T10:15:00+00:00"
        b11 = "2026-01-02T11:15:00+00:00"

        for pid, root in (
            ("p-main", "/repos/app"),
            ("p-wt1", "/repos/app/.claude/worktrees/feat"),
            ("p-removed-wt", "/repos/app/.claude/worktrees/gone"),
            ("p-removed-orphan", "/missing/orphan"),
            ("p-miss", "/unmapped/repo"),
        ):
            conn.execute(
                "INSERT INTO projects(id, root, created_at) VALUES (?, ?, 'now')",
                (pid, root),
            )

        def add_job_and_attempt(
            job_id: str, project_id: str, duration_ms: int | None, finished_at: str = b10,
        ) -> None:
            conn.execute(
                "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json,"
                " created_at, finished_at, updated_at) VALUES (?, ?, 'worker', 'base', 's', 'succeeded', '{}', ?, ?, ?)",
                (job_id, project_id, finished_at, finished_at, finished_at),
            )
            _insert_attempt_row(
                conn, job_id, 1,
                started_at=finished_at, finished_at=finished_at, duration_ms=duration_ms,
            )

        # Two active worktrees of /repos/app with unequal attempt counts -> weighted mean:
        # main: 1 attempt (100ms), wt1: 3 attempts (500ms, 500ms, 0ms) -> (100 + 1000) / 4 = 275.0
        # Also include a NULL duration attempt on main which must not count in denominator.
        add_job_and_attempt("j-main-1", "p-main", 100)
        add_job_and_attempt("j-main-null", "p-main", None)
        add_job_and_attempt("j-wt-1", "p-wt1", 500)
        add_job_and_attempt("j-wt-2", "p-wt1", 500)
        add_job_and_attempt("j-wt-zero", "p-wt1", 0)

        # Removed worktree (inside known repo) and removed orphan both map to REMOVED_WORKTREES_GROUP:
        # (200 + 400) / 2 = 300.0
        add_job_and_attempt("j-rem-wt", "p-removed-wt", 200)
        add_job_and_attempt("j-rem-orphan", "p-removed-orphan", 400)

        # Cache miss uses raw project root; zero duration counts -> 0.0
        add_job_and_attempt("j-miss", "p-miss", 0)

        # Bucket 11 has only a NULL-duration attempt -> key stays absent (gap).
        add_job_and_attempt("j-b11-null", "p-main", None, finished_at=b11)

        repo_map = RepoMap()
        repo_map._entries = {
            "/repos/app": RepoInfo(repo_root="/repos/app", branch="main", removed=False),
            "/repos/app/.claude/worktrees/feat": RepoInfo(
                repo_root="/repos/app", branch="feat", removed=False,
            ),
            "/repos/app/.claude/worktrees/gone": RepoInfo(
                repo_root="/repos/app", branch="gone", removed=True,
            ),
            "/missing/orphan": RepoInfo(
                repo_root=REMOVED_WORKTREES_GROUP, branch="", removed=True,
            ),
        }

        result = get_stats(db, 1, 0, now=now, repos=repo_map)
        by_start = {entry["start_s"]: entry for entry in result["series"]}
        bucket_10 = by_start[int(datetime(2026, 1, 2, 10, 0, 0, tzinfo=UTC).timestamp())]
        bucket_11 = by_start[int(datetime(2026, 1, 2, 11, 0, 0, tzinfo=UTC).timestamp())]
        bucket_09 = by_start[int(datetime(2026, 1, 2, 9, 0, 0, tzinfo=UTC).timestamp())]

        assert "mean_attempt_duration_ms_by_target" not in bucket_10
        assert bucket_10["mean_attempt_duration_ms_by_project"] == {
            "/repos/app": pytest.approx(275.0),
            REMOVED_WORKTREES_GROUP: pytest.approx(300.0),
            "/unmapped/repo": 0.0,
        }
        assert bucket_11["mean_attempt_duration_ms_by_project"] == {}
        assert bucket_09["mean_attempt_duration_ms_by_project"] == {}

        # Calling get_stats without repos still works using raw project roots.
        raw_result = get_stats(db, 1, 0, now=now)
        raw_b10 = next(
            entry for entry in raw_result["series"]
            if entry["start_s"] == int(datetime(2026, 1, 2, 10, 0, 0, tzinfo=UTC).timestamp())
        )
        assert raw_b10["mean_attempt_duration_ms_by_project"] == {
            "/repos/app": 100.0,
            "/repos/app/.claude/worktrees/feat": pytest.approx(1000 / 3),
            "/repos/app/.claude/worktrees/gone": 200.0,
            "/missing/orphan": 400.0,
            "/unmapped/repo": 0.0,
        }
    finally:
        db._connection.close()


_NS_NOW = datetime(2026, 1, 3, 0, 0, 0, tzinfo=UTC)
_NS_B10 = "2026-01-02T10:15:00+00:00"
_NS_B11 = "2026-01-02T11:15:00+00:00"


def _ns_job(connection: sqlite3.Connection, job_id: str, project_id: str, agent: str, state: str = "succeeded") -> None:
    connection.execute(
        "INSERT OR IGNORE INTO projects(id, root, created_at) VALUES (?, ?, 'now')", (project_id, f"/{project_id}"),
    )
    connection.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json, created_at, finished_at, updated_at)"
        " VALUES (?, ?, ?, 'base', 's', ?, '{}', ?, ?, ?)",
        (job_id, project_id, agent, state, _NS_B10, None if state == "running" else _NS_B10, _NS_B10),
    )


def _ns_bucket(result: dict, hour: int) -> dict:
    start_s = int(datetime(2026, 1, 2, hour, 0, 0, tzinfo=UTC).timestamp())
    return next(entry for entry in result["series"] if entry["start_s"] == start_s)


def test_stats_new_sessions_counts_v7_attempts_by_target_agent_project_and_bucket() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        _ns_job(conn, "j1", "pa", "worker")
        _ns_job(conn, "j2", "pb", "review")
        _insert_attempt_row(conn, "j1", 1, target="t-b", backend="codex", started_at=_NS_B10, new_session=1)
        _insert_attempt_row(conn, "j1", 2, target="t-b", backend="codex", started_at=_NS_B10, new_session=0)
        _insert_attempt_row(conn, "j1", 3, target="t-a", backend="claude", started_at=_NS_B11, new_session=1)
        _insert_attempt_row(conn, "j2", 1, target="t-a", backend="claude", started_at=_NS_B10, new_session=1)
        _insert_attempt_row(conn, "j2", 2, target="t-b", backend="codex", started_at=_NS_B10, new_session=1)
        result = get_stats(db, 1, 0, now=_NS_NOW)
        assert result["new_sessions"] == {
            "total": 4,
            "unknown_attempts": 0,
            "by_target": [
                {"target": "t-a", "backend": "claude", "sessions": 2},
                {"target": "t-b", "backend": "codex", "sessions": 2},
            ],
            "by_agent": {"worker": 2, "review": 2},
            "by_project": {"/pa": 2, "/pb": 2},
        }
        assert _ns_bucket(result, 10)["new_sessions_by_target"] == {"t-b": 2, "t-a": 1}
        assert _ns_bucket(result, 10)["new_sessions_unknown"] == 0
        assert _ns_bucket(result, 11)["new_sessions_by_target"] == {"t-a": 1}
        assert _ns_bucket(result, 9)["new_sessions_by_target"] == {}
    finally:
        db._connection.close()


def test_stats_new_sessions_counts_pre_v7_attempts_as_unknown_not_zero() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        _ns_job(conn, "j1", "pa", "worker")
        _insert_attempt_row(conn, "j1", 1, started_at=_NS_B10)
        _insert_attempt_row(conn, "j1", 2, started_at=_NS_B11)
        result = get_stats(db, 1, 0, now=_NS_NOW)
        assert result["new_sessions"] == {
            "total": 0, "unknown_attempts": 2, "by_target": [], "by_agent": {}, "by_project": {},
        }
        assert _ns_bucket(result, 10)["new_sessions_unknown"] == 1
        assert _ns_bucket(result, 11)["new_sessions_unknown"] == 1
        assert _ns_bucket(result, 10)["new_sessions_by_target"] == {}
    finally:
        db._connection.close()


def test_stats_new_sessions_mixed_window_and_running_attempt() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        _ns_job(conn, "j1", "pa", "worker")
        _ns_job(conn, "j2", "pa", "worker", state="running")
        _insert_attempt_row(conn, "j1", 1, target="t-a", started_at=_NS_B10)
        _insert_attempt_row(conn, "j1", 2, target="t-a", started_at=_NS_B10, new_session=0)
        _insert_attempt_row(conn, "j1", 3, target="t-a", started_at=_NS_B10, new_session=1)
        _insert_attempt_row(conn, "j2", 1, target="", backend="", state="running", started_at=_NS_B10, new_session=1)
        result = get_stats(db, 1, 0, now=_NS_NOW)
        sessions = result["new_sessions"]
        assert sessions["total"] == 2
        assert sessions["unknown_attempts"] == 1
        assert sessions["by_target"] == [
            {"target": "", "backend": "", "sessions": 1},
            {"target": "t-a", "backend": "codex", "sessions": 1},
        ]
        assert sessions["by_agent"] == {"worker": 2}
        assert sessions["by_project"] == {"/pa": 2}
        bucket = _ns_bucket(result, 10)
        assert bucket["new_sessions_by_target"] == {"t-a": 1, "": 1}
        assert bucket["new_sessions_unknown"] == 1
    finally:
        db._connection.close()


def test_stats_count_host_jobs_as_jobs_and_skip_token_failover_and_new_session_metrics() -> None:
    db = _empty_db()
    try:
        conn = db._connection
        _ns_job(conn, "daemon", "pa", "worker")
        _ns_job(conn, "host", "pa", "worker")
        conn.execute("UPDATE jobs SET owner='host' WHERE id='host'")
        _insert_attempt_row(
            conn, "daemon", 1, target="t-a", backend="claude", model="m1", started_at=_NS_B10, finished_at=_NS_B10,
            duration_ms=1000, tok_input=10, tok_output=5, new_session=1,
        )
        _insert_attempt_row(
            conn, "host", 1, target="host", backend="claude", model="sonnet", started_at=_NS_B10, finished_at=_NS_B10,
            duration_ms=2000, tok_input=100, tok_output=50, new_session=1,
        )
        result = get_stats(db, 1, 0, now=_NS_NOW)
        assert result["work_delegated"]["by_state"] == {"succeeded": 2}
        assert result["work_delegated"]["by_agent"] == {"worker": {"succeeded": 2}}
        assert result["tokens"]["total"]["jobs"] == 1
        assert (result["tokens"]["total"]["input"], result["tokens"]["total"]["output"]) == (10, 5)
        assert set(result["tokens"]["by_target"]) == {"t-a"}
        assert result["failover_saves"]["attempts_by_reason"] == {"initial": 1}
        assert result["new_sessions"]["total"] == 1
        assert result["new_sessions"]["by_target"] == [{"target": "t-a", "backend": "claude", "sessions": 1}]
        bucket = _ns_bucket(result, 10)
        assert bucket["jobs_finished_by_state"] == {"succeeded": 2}
        assert bucket["attempts_by_reason"] == {"initial": 1}
        assert bucket["new_sessions_by_target"] == {"t-a": 1}
        assert set(bucket["tokens_by_model"]) == {"m1"}
    finally:
        db._connection.close()
