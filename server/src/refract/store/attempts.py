"""Attempt rows: one per target try of a job."""

from __future__ import annotations

import json
import sqlite3
from collections.abc import Mapping
from typing import Any

from refract.store import questions
from refract.store.pool import writes
from refract.store.schema import utc_now


class AttemptNotRunning(Exception):
    """The attempt is missing or no longer running, so its steps cannot be updated."""


HOST_TARGET = "host"
TOKEN_COLUMNS = (
    ("context_used", "tok_context_used"),
    ("context_window", "tok_context_window"),
    ("input", "tok_input"),
    ("output", "tok_output"),
    ("cache_read", "tok_cache_read"),
    ("cache_write", "tok_cache_write"),
)
TOKEN_KEYS = tuple(key for key, _column in TOKEN_COLUMNS)
_SERIALIZED_KEYS = (
    "seq",
    "reason",
    "target",
    "backend",
    "model",
    "reasoning",
    "state",
    "failure_kind",
    "started_at",
    "finished_at",
    "duration_ms",
)


def serialize(row: Mapping[str, Any]) -> dict[str, Any]:
    """Serialize one attempt row for MCP `wait` and dashboard job detail."""
    return {
        **{key: row[key] for key in _SERIALIZED_KEYS},
        "replay_safe": bool(row["replay_safe"]),
        "tokens": {key: row[column] for key, column in TOKEN_COLUMNS},
    }


def latest_session(attempt_list: list[dict[str, Any]]) -> str | None:
    """The worker CLI session of the newest attempt that recorded one, or None."""
    return next((item["backend_session_id"] for item in reversed(attempt_list) if item.get("backend_session_id")), None)


def token_values(tokens: dict[str, int | None] | None) -> tuple[int | None, ...]:
    """Token counters in column order; a missing key stays NULL."""
    tokens = tokens or {}
    return tuple(tokens.get(key) for key, _column in TOKEN_COLUMNS)


def backend_for_target(plan_json: str, target: str) -> str:
    try:
        targets = json.loads(plan_json).get("targets", [])
        if isinstance(targets, list):
            backend = next((item.get("backend") for item in targets
                            if isinstance(item, dict) and item.get("id") == target), "")
            return backend if isinstance(backend, str) else ""
    except (ValueError, TypeError, AttributeError):
        pass
    return ""


def for_job(conn: sqlite3.Connection, job_id: str) -> list[dict[str, Any]]:
    rows = conn.execute("SELECT * FROM attempts WHERE job_id=? ORDER BY seq", (job_id,)).fetchall()
    return [dict(row) for row in rows]


def counts_by_reason(conn: sqlite3.Connection, since: str) -> dict[str, int]:
    """Attempts of daemon jobs started at or after `since`, counted by reason."""
    rows = conn.execute(
        "SELECT a.reason, COUNT(*) FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id"
        " WHERE a.started_at >= ? AND COALESCE(j.owner, 'daemon') != 'host' GROUP BY a.reason ORDER BY a.reason",
        (since,),
    ).fetchall()
    return {row[0]: row[1] for row in rows}


def new_session_rows(conn: sqlite3.Connection, since: str, until: str) -> list[sqlite3.Row]:
    """Daemon job attempts started in `[since, until)` whose `new_session` is 1 or NULL, with job agent and project root."""
    return conn.execute(
        "SELECT a.target, a.backend, a.new_session, j.agent, COALESCE(p.root, '') AS project_root"
        " FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id LEFT JOIN projects p ON p.id = j.project_id"
        " WHERE a.started_at >= ? AND a.started_at < ? AND (a.new_session IS NULL OR a.new_session = 1)"
        " AND COALESCE(j.owner, 'daemon') != 'host'",
        (since, until),
    ).fetchall()


@writes
def begin(conn: sqlite3.Connection, job_id: str, target: str, reasoning: str = "") -> int:
    """Open an attempt on `target`; an open attempt on the same target is reused. Returns the attempt id."""
    rows = conn.execute("SELECT * FROM attempts WHERE job_id=? ORDER BY seq", (job_id,)).fetchall()
    last = rows[-1] if rows else None
    if last is not None and last["state"] == "running":
        if last["target"] == target:
            return last["id"]
        _close(conn, last["id"], "failed", "transient")
    reason = "initial" if last is None else "fallback" if last["target"] != target else "retry"
    return _insert(conn, job_id, len(rows) + 1, reason, target, "running", None, reasoning)


@writes
def begin_with_reason(
    conn: sqlite3.Connection, job_id: str, target: str, reason: str, reasoning: str = "",
    new_session: bool | None = None, backend_session_id: str = "",
) -> int:
    """Open a `running` attempt on `target` with the reason the runner chose. Returns the attempt id."""
    seq = conn.execute("SELECT COUNT(*) FROM attempts WHERE job_id=?", (job_id,)).fetchone()[0] + 1
    return _insert(conn, job_id, seq, reason, target, "running", None, reasoning, new_session, backend_session_id)


@writes
def record_session(conn: sqlite3.Connection, attempt_id: int, backend_session_id: str) -> None:
    """Store the worker CLI session that the attempt used; an empty ID changes nothing."""
    if backend_session_id:
        conn.execute("UPDATE attempts SET backend_session_id=? WHERE id=?", (backend_session_id, attempt_id))


@writes
def begin_host(conn: sqlite3.Connection, job_id: str, model: str) -> int:
    """Open attempt 1 of a host job: target `host`, reason `initial`, and the model alias. Returns the attempt id."""
    return _insert(conn, job_id, 1, "initial", HOST_TARGET, "running", model)


@writes
def finish(
    conn: sqlite3.Connection, attempt_id: int, state: str, *, failure_kind: str | None, replay_safe: bool,
    model: str, duration_ms: int | None, tokens: dict[str, int | None] | None,
) -> None:
    """Close one attempt with its own outcome, duration, and tokens; its open questions expire in the same transaction."""
    conn.execute(
        """UPDATE attempts SET state=?, failure_kind=?, model=?, finished_at=?, duration_ms=?, replay_safe=?,
           tok_context_used=?, tok_context_window=?, tok_input=?, tok_output=?, tok_cache_read=?, tok_cache_write=?
           WHERE id=?""",
        (state, failure_kind, model or None, utc_now(), duration_ms, int(bool(replay_safe)),
         *token_values(tokens), attempt_id),
    )
    questions.expire_open_for_attempt(conn, attempt_id)


def finish_job_attempts(
    conn: sqlite3.Connection, job_id: str, state: str, *, target: str, failure_kind: str | None,
    model: str, duration_ms: int | None, tokens: dict[str, int | None] | None, attempts: int | None,
    replay_safe: bool | None = None,
) -> None:
    """Close the job's attempt rows; the last one carries the final state and the job totals.

    With nothing to record (no attempt rows and no target) no row is written. An `attempts` count above the rows
    present adds `retry` rows so the table holds that many. `replay_safe` is the final attempt's value; rows closed
    before it were followed by a retry or fallback, which the runtime allows only for replay-safe attempts. A
    `resume` row can also follow an attempt that is not replay safe.
    """
    rows = conn.execute("SELECT * FROM attempts WHERE job_id=? ORDER BY seq", (job_id,)).fetchall()
    target = target or (rows[-1]["target"] if rows else "")
    if not rows and not target:
        return
    open_row = rows[-1] if rows and rows[-1]["state"] == "running" else None
    total = max(attempts or 1, len(rows) + (0 if open_row else 1))
    if open_row is not None and total == len(rows):
        final_id = open_row["id"]
    else:
        if open_row is not None:
            _close(conn, open_row["id"], "failed", "transient")
        for seq in range(len(rows) + 1, total + 1):
            final_id = _insert(conn, job_id, seq, "initial" if seq == 1 else "retry", target, "running", None)
            if seq < total:
                _close(conn, final_id, "failed", "transient")
    conn.execute(
        """UPDATE attempts SET state=?, failure_kind=?, target=?, model=?, finished_at=?, duration_ms=?, replay_safe=?,
           tok_context_used=?, tok_context_window=?, tok_input=?, tok_output=?, tok_cache_read=?, tok_cache_write=?
           WHERE id=?""",
        (state, failure_kind, target, model or None, utc_now(), duration_ms, int(bool(replay_safe)),
         *token_values(tokens), final_id),
    )


def mark_replay_safe(conn: sqlite3.Connection, job_id: str, replay_safe: bool) -> None:
    """Record the evidence for the job's open attempt: it streamed and ran no tool."""
    conn.execute("UPDATE attempts SET replay_safe=? WHERE job_id=? AND state='running'", (int(replay_safe), job_id))


def parse_steps(raw: str | None) -> list[dict[str, str]] | None:
    """Decode a stored steps JSON column, or return None when absent or malformed."""
    if raw is None:
        return None
    try:
        parsed = json.loads(raw)
    except ValueError:
        return None
    return parsed if isinstance(parsed, list) else None


def latest_steps(conn: sqlite3.Connection, job_id: str) -> list[dict[str, str]] | None:
    """Return the parsed steps of the job's latest attempt, or None."""
    row = conn.execute(
        "SELECT steps FROM attempts WHERE job_id=? ORDER BY seq DESC LIMIT 1", (job_id,)
    ).fetchone()
    return None if row is None else parse_steps(row["steps"])


@writes
def update_steps(conn: sqlite3.Connection, attempt_id: int, steps: list[dict[str, str]]) -> bool:
    """Write `steps` to a running attempt; return False when equal, raise `AttemptNotRunning` otherwise."""
    row = conn.execute("SELECT state, steps FROM attempts WHERE id=?", (attempt_id,)).fetchone()
    if row is None or row["state"] != "running":
        raise AttemptNotRunning(str(attempt_id))
    encoded = json.dumps(steps, ensure_ascii=False, separators=(",", ":"))
    if row["steps"] is not None and (row["steps"] == encoded or parse_steps(row["steps"]) == steps):
        return False
    changed = conn.execute(
        "UPDATE attempts SET steps=? WHERE id=? AND state='running'",
        (encoded, attempt_id),
    ).rowcount
    if changed != 1:
        raise AttemptNotRunning(str(attempt_id))
    return True


def close_running(conn: sqlite3.Connection, job_id: str, state: str) -> None:
    conn.execute(
        "UPDATE attempts SET state=?, finished_at=? WHERE job_id=? AND state='running'", (state, utc_now(), job_id)
    )


def _close(conn: sqlite3.Connection, attempt_id: int, state: str, failure_kind: str | None) -> None:
    conn.execute(
        "UPDATE attempts SET state=?, failure_kind=?, finished_at=? WHERE id=?",
        (state, failure_kind, utc_now(), attempt_id),
    )


def _insert(
    conn: sqlite3.Connection, job_id: str, seq: int, reason: str, target: str, state: str,
    model: str | None, reasoning: str = "", new_session: bool | None = None, backend_session_id: str = "",
) -> int:
    plan = conn.execute("SELECT plan_json FROM jobs WHERE id=?", (job_id,)).fetchone()
    backend = backend_for_target(plan["plan_json"], target) if plan else ""
    rowid = conn.execute(
        "INSERT INTO attempts(job_id, seq, reason, target, backend, model, reasoning, state, started_at, new_session, "
        "backend_session_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        (job_id, seq, reason, target, backend, model, reasoning, state, utc_now(),
         None if new_session is None else int(new_session), backend_session_id or None),
    ).lastrowid
    if rowid is None:
        raise RuntimeError("INSERT INTO attempts did not return a rowid")
    return rowid
