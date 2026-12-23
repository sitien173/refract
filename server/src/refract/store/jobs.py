"""Projects and jobs: compare-and-set transitions, one-transaction terminal writes, listings, retention."""

from __future__ import annotations

import base64
import json
import sqlite3
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from typing import Any

from refract.models import TERMINAL_STATES
from refract.store import attempts as attempt_rows
from refract.store import boards, health, questions, sessions
from refract.store.job_titles import TITLE_COLUMNS, TITLE_JOINS, error_head, with_title
from refract.store.pool import tx, writes
from refract.store.schema import utc_now
from refract.store.sessions import phase_session

EMPTY_REPLY = "The job returned an empty reply."
_TERMINAL = tuple(sorted(TERMINAL_STATES))
_TERMINAL_SQL = ",".join("?" for _ in _TERMINAL)
DISMISSABLE_STATES = ("failed", "cancelled", "interrupted")
_DISMISSABLE_SQL = ",".join("?" for _ in DISMISSABLE_STATES)
_LATEST = "SELECT a.{column} FROM attempts a WHERE a.job_id=j.id {extra} ORDER BY a.seq DESC LIMIT 1"
_TARGET = "COALESCE((" + _LATEST.format(column="target", extra="") + "), '')"
_EFFECTIVE_REASONING = "COALESCE((" + _LATEST.format(column="reasoning", extra="") + "), '')"
MAX_SEARCH_LENGTH = 200
_SEARCH_COLUMNS = (
    "j.id",
    "COALESCE(p.root, '')",
    "j.state",
    "j.agent",
    "j.profile",
    _TARGET,
    "j.session",
)
# Model, duration, and token totals live on attempts; the job row reports them through these columns.
DERIVED = ", ".join([
    f"{_TARGET} AS target",
    f"{_EFFECTIVE_REASONING} AS effective_reasoning",
    "(" + _LATEST.format(column="model", extra="") + ") AS model",
    "(" + _LATEST.format(column="steps", extra="") + ") AS steps",
    "(SELECT SUM(a.duration_ms) FROM attempts a WHERE a.job_id=j.id) AS duration_ms",
    *(f"(SELECT SUM(a.{column}) FROM attempts a WHERE a.job_id=j.id) AS {column}"
      for column in ("tok_input", "tok_output", "tok_cache_read", "tok_cache_write")),
    *(f"({_LATEST.format(column=column, extra=f'AND a.{column} IS NOT NULL')}) AS {column}"
      for column in ("tok_context_used", "tok_context_window")),
])
RECORD = f"SELECT j.*, {DERIVED} FROM jobs j"
_ACTIVE_OVERVIEW_SQL = (
    "WITH active_jobs AS ("
    " SELECT id, project_id, state, agent, profile, created_at, started_at, plan_json, board_id, phase, prompt"
    " FROM jobs WHERE state = 'queued'"
    " UNION ALL"
    " SELECT id, project_id, state, agent, profile, created_at, started_at, plan_json, board_id, phase, prompt"
    " FROM jobs WHERE state = 'running'"
    ")"
    " SELECT j.id, j.state, j.agent, j.profile, COALESCE(p.root, '') AS project_root,"
    " j.created_at, j.started_at, j.plan_json,"
    " COALESCE(a.target, '') AS target,"
    " COALESCE(a.reasoning, '') AS effective_reasoning,"
    " a.seq AS attempt_seq,"
    " a.started_at AS attempt_started_at,"
    " a.steps AS steps,"
    f" {TITLE_COLUMNS}"
    " FROM active_jobs j"
    " LEFT JOIN projects p ON j.project_id = p.id"
    f"{TITLE_JOINS}"
    " LEFT JOIN attempts a ON a.id = ("
    "  SELECT a2.id FROM attempts a2 WHERE a2.job_id = j.id ORDER BY a2.seq DESC LIMIT 1"
    " )"
    " ORDER BY j.created_at, j.id"
)
_RECENT_FAILURES_COUNT_SQL = (
    "SELECT COUNT(*) FROM jobs"
    " WHERE state = 'failed' AND dismissed = 0 AND COALESCE(finished_at, updated_at) >= ?"
)
_RECENT_FAILURES_SQL = (
    f"SELECT j.id, j.agent, {_TARGET} AS target, j.failure_kind,"
    " COALESCE(j.finished_at, j.updated_at) AS finished_at,"
    " COALESCE(p.root, '') AS project_root, j.error,"
    f" {TITLE_COLUMNS}"
    " FROM jobs j"
    " LEFT JOIN projects p ON j.project_id = p.id"
    f"{TITLE_JOINS}"
    " WHERE j.state = 'failed' AND j.dismissed = 0 AND COALESCE(j.finished_at, j.updated_at) >= ?"
    " ORDER BY COALESCE(j.finished_at, j.updated_at) DESC, j.id DESC"
    " LIMIT ?"
)


def encode_cursor(created_at: str, job_id: str) -> str:
    raw = json.dumps([created_at, job_id]).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii")


def decode_cursor(cursor: str) -> tuple[str, str]:
    try:
        data = json.loads(base64.urlsafe_b64decode(cursor.encode("ascii")).decode("utf-8"))
        if isinstance(data, list) and len(data) == 2 and all(isinstance(item, str) for item in data):
            return data[0], data[1]
    except Exception as exc:
        raise ValueError("Invalid cursor") from exc
    raise ValueError("Invalid cursor")


@dataclass
class Pruned:
    content: list[str] = field(default_factory=list)
    rows: list[str] = field(default_factory=list)


@writes
def upsert_project(conn: sqlite3.Connection, project_id: str, root: str) -> dict[str, Any]:
    existing = conn.execute("SELECT id, created_at FROM projects WHERE root=?", (root,)).fetchone()
    created_at = existing["created_at"] if existing else utc_now()
    resolved_id = existing["id"] if existing else project_id
    conn.execute(
        "INSERT INTO projects(id, root, created_at) VALUES (?, ?, ?) ON CONFLICT(id) DO UPDATE SET root=excluded.root",
        (resolved_id, root, created_at),
    )
    return {"id": resolved_id, "root": root, "created_at": created_at}


def get_project(conn: sqlite3.Connection, project_id: str) -> dict[str, Any] | None:
    row = conn.execute("SELECT * FROM projects WHERE id=?", (project_id,)).fetchone()
    return dict(row) if row else None


def list_projects(conn: sqlite3.Connection) -> list[dict[str, Any]]:
    return [dict(row) for row in conn.execute("SELECT * FROM projects ORDER BY root")]


@writes
def create(
    conn: sqlite3.Connection, *, job_id: str, project_id: str, agent: str, profile: str, prompt: str,
    plan_json: str, session: str, fresh: bool = False, from_job: str = "", target_pin: str = "",
    board_id: str | None = None, phase: int | None = None,
) -> None:
    now = utc_now()
    conn.execute(
        """INSERT INTO jobs(id, project_id, agent, profile, target_pin, session, fresh, from_job, prompt,
           state, plan_json, created_at, updated_at, board_id, phase)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?)""",
        (job_id, project_id, agent, profile, target_pin, session, 1 if fresh else 0, from_job, prompt,
         plan_json, now, now, board_id, phase),
    )


@writes
def create_host(
    conn: sqlite3.Connection, *, job_id: str, project_id: str, agent: str, profile: str, prompt: str,
    plan_json: str, session: str, board_id: str, phase: int,
) -> None:
    """Insert a host job already `running`; it has no process, so `pgid` stays null."""
    now = utc_now()
    conn.execute(
        """INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, started_at,
           updated_at, board_id, phase, owner)
           VALUES (?, ?, ?, ?, ?, ?, 'running', ?, ?, ?, ?, ?, ?, 'host')""",
        (job_id, project_id, agent, profile, session, prompt, plan_json, now, now, now, board_id, phase),
    )


def record(conn: sqlite3.Connection, job_id: str) -> dict[str, Any] | None:
    row = conn.execute(f"{RECORD} WHERE j.id=?", (job_id,)).fetchone()
    return dict(row) if row else None


@writes
def start(conn: sqlite3.Connection, job_id: str) -> bool:
    """Move a queued job to running; false when it is not queued."""
    now = utc_now()
    return conn.execute(
        "UPDATE jobs SET state='running', error='', started_at=?, updated_at=? WHERE id=? AND state='queued'",
        (now, now, job_id),
    ).rowcount == 1


@writes
def set_pgid(conn: sqlite3.Connection, job_id: str, pgid: int) -> None:
    conn.execute("UPDATE jobs SET pgid=? WHERE id=?", (pgid, job_id))


@writes
def set_workspace_root(conn: sqlite3.Connection, job_id: str, root: str) -> None:
    conn.execute("UPDATE jobs SET workspace_root=? WHERE id=?", (root, job_id))


@writes
def set_dismissed(conn: sqlite3.Connection, job_id: str, dismissed: bool) -> str:
    """Set `dismissed` for a failed, cancelled, or interrupted job without altering `updated_at`."""
    updated = conn.execute(
        f"UPDATE jobs SET dismissed = ? WHERE id = ? AND state IN ({_DISMISSABLE_SQL})",
        (1 if dismissed else 0, job_id, *DISMISSABLE_STATES),
    ).rowcount
    if updated == 1:
        return "updated"
    row = conn.execute("SELECT state FROM jobs WHERE id = ?", (job_id,)).fetchone()
    return "unknown_job" if row is None else "invalid_state"


def _result_body(job_id: str, reply: str) -> str:
    """The reply as a post body; above the post limit it keeps the first part and ends with the job ID line."""
    if not reply.strip():
        return EMPTY_REPLY
    return questions.post_body(reply, f"\nFull result: job {job_id}")


def _post_result(conn: sqlite3.Connection, job_id: str, reply: str) -> None:
    """Add the `result` post of a succeeded board job inside the caller's transaction; a job without a board adds none."""
    binding = questions.board_binding(conn, job_id)
    if binding is not None:
        boards.add_post(
            conn, binding[0], phase=binding[1], author_kind="job", author_job_id=job_id, kind="result",
            body=_result_body(job_id, reply), mentions=(),
        )


def finish(
    conn: sqlite3.Connection, job_id: str, state: str, *, result: str = "", error: str = "",
    failure_kind: str | None = None, target: str = "", model: str = "", duration_ms: int | None = None,
    tokens: dict[str, int | None] | None = None, attempts: int | None = None, replay_safe: bool | None = None,
    queued_only: bool = False, next_target: str = "",
) -> bool:
    """Compare-and-set a job to a terminal state; `queued_only` matches a `queued` job and nothing else.

    State, result, final attempt row, probe release, and sticky route commit in one transaction. A job that is
    already terminal or missing changes nothing and the call returns false.
    """
    with tx(conn):
        now = utc_now()
        changed = conn.execute(
            """UPDATE jobs SET state=?, result=?, error=?, failure_kind=?, next_target=?, finished_at=?, updated_at=?
               WHERE id=? AND state IN ({states})""".format(states="'queued'" if queued_only else "'queued', 'running'"),
            (state, result, error, failure_kind, next_target, now, now, job_id),
        ).rowcount == 1
        if not changed:
            return False
        questions.expire_open(conn, job_id)
        attempt_rows.finish_job_attempts(
            conn, job_id, state, target=target, failure_kind=failure_kind, model=model,
            duration_ms=duration_ms, tokens=tokens, attempts=attempts, replay_safe=replay_safe,
        )
        health.release_job_probes(conn, job_id)
        if state == "succeeded":
            _post_result(conn, job_id, result)
            row = conn.execute(f"{RECORD} WHERE j.id=?", (job_id,)).fetchone()
            if row["target"]:
                sessions.set_sticky_target(
                    conn, row["project_id"], phase_session(row["session"], row["phase"]), row["agent"], row["target"],
                )
        return True


def finish_host(conn: sqlite3.Connection, job_id: str, state: str, *, result: str = "", error: str = "") -> bool:
    """Compare-and-set a running host job to a terminal state; close and lease expiry both use this one write.

    The state, the result, the running attempt, the open questions, and a succeeded job's `result` post change in one
    transaction. A job that is
    not a running host job changes nothing and the call returns false. Unlike `finish`, it sets no sticky target.
    """
    with tx(conn):
        now = utc_now()
        changed = conn.execute(
            "UPDATE jobs SET state=?, result=?, error=?, finished_at=?, updated_at=? "
            "WHERE id=? AND owner='host' AND state='running'",
            (state, result, error, now, now, job_id),
        ).rowcount == 1
        if changed:
            questions.expire_open(conn, job_id)
            attempt_rows.close_running(conn, job_id, state)
            if state == "succeeded":
                _post_result(conn, job_id, result)
        return changed


@writes
def interrupt_running(conn: sqlite3.Connection) -> list[dict[str, Any]]:
    """Mark every running job interrupted and return the rows as they were."""
    rows = [dict(row) for row in conn.execute(f"{RECORD} WHERE j.state='running' ORDER BY j.created_at").fetchall()]
    now = utc_now()
    questions.expire_all_open(conn)
    for row in rows:
        if conn.execute(
            "UPDATE jobs SET state='interrupted', updated_at=?, finished_at=? WHERE id=? AND state='running'",
            (now, now, row["id"]),
        ).rowcount:
            attempt_rows.close_running(conn, row["id"], "interrupted")
    return rows


def queued(conn: sqlite3.Connection) -> list[tuple[str, str]]:
    rows = conn.execute("SELECT id, project_id FROM jobs WHERE state='queued' ORDER BY created_at, id")
    return [(row["id"], row["project_id"]) for row in rows]


def phase_has_active_job(conn: sqlite3.Connection, board_id: str, phase: int) -> bool:
    row = conn.execute(
        "SELECT 1 FROM jobs WHERE board_id=? AND phase=? AND state IN ('queued', 'running') LIMIT 1", (board_id, phase),
    ).fetchone()
    return row is not None


def active_counts(conn: sqlite3.Connection) -> dict[str, int]:
    rows = conn.execute("SELECT state, COUNT(*) FROM jobs WHERE state IN ('queued', 'running') GROUP BY state")
    counts = {row[0]: row[1] for row in rows}
    return {"queued": counts.get("queued", 0), "running": counts.get("running", 0)}


def live(conn: sqlite3.Connection, *, limit: int = 50) -> list[dict[str, Any]]:
    """Running jobs ordered by start time then id, capped at `limit`."""
    if limit <= 0:
        return []
    model = "(" + _LATEST.format(column="model", extra="") + ") AS model"
    steps = "(" + _LATEST.format(column="steps", extra="") + ") AS steps"
    sql = (
        f"SELECT j.id, j.state, j.agent, j.profile, {_TARGET} AS target, {model}, "
        f"COALESCE(p.root, '') AS project_root, j.started_at, j.updated_at, {steps}, j.events_committed "
        "FROM jobs j LEFT JOIN projects p ON j.project_id = p.id "
        "WHERE j.state = 'running' "
        "ORDER BY j.started_at ASC, j.id ASC LIMIT ?"
    )
    return [dict(row) for row in conn.execute(sql, (limit,)).fetchall()]


def active_overview(conn: sqlite3.Connection) -> list[dict[str, Any]]:
    rows = conn.execute(_ACTIVE_OVERVIEW_SQL).fetchall()
    return [with_title(dict(row)) for row in rows]


def recent_failures(conn: sqlite3.Connection, since: str, *, limit: int = 10) -> tuple[int, list[dict[str, Any]]]:
    total = int(conn.execute(_RECENT_FAILURES_COUNT_SQL, (since,)).fetchone()[0])
    rows = conn.execute(_RECENT_FAILURES_SQL, (since, limit)).fetchall()
    failures = []
    for row in rows:
        item = with_title(dict(row))
        item["error_head"] = error_head(item.pop("error"))
        failures.append(item)
    return total, failures


def for_project(conn: sqlite3.Connection, project_id: str) -> list[dict[str, Any]]:
    rows = conn.execute(f"{RECORD} WHERE j.project_id=? ORDER BY j.created_at DESC", (project_id,))
    return [dict(row) for row in rows]


def overview(
    conn: sqlite3.Connection, project_id: str, recent_limit: int
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], int]:
    """Active records, the newest terminal records, and the count of older terminal jobs."""
    active = conn.execute(
        f"{RECORD} WHERE j.project_id=? AND j.state NOT IN ({_TERMINAL_SQL}) ORDER BY j.created_at DESC",
        (project_id, *_TERMINAL),
    ).fetchall()
    recent = conn.execute(
        f"{RECORD} WHERE j.project_id=? AND j.state IN ({_TERMINAL_SQL}) ORDER BY j.updated_at DESC, j.id DESC LIMIT ?",
        (project_id, *_TERMINAL, recent_limit),
    ).fetchall()
    total = conn.execute(
        f"SELECT COUNT(*) FROM jobs WHERE project_id=? AND state IN ({_TERMINAL_SQL})", (project_id, *_TERMINAL)
    ).fetchone()[0]
    return [dict(row) for row in active], [dict(row) for row in recent], max(0, int(total) - len(recent))


def checkout_active(conn: sqlite3.Connection, project_id: str) -> bool:
    """True when a job of the project that has no workspace is queued or running."""
    row = conn.execute(
        f"SELECT 1 FROM jobs WHERE project_id=? AND workspace_root IS NULL AND state NOT IN ({_TERMINAL_SQL}) LIMIT 1",
        (project_id, *_TERMINAL),
    ).fetchone()
    return row is not None


def summaries(
    conn: sqlite3.Connection, *, state: str | None, project_id: str | None, agent: str | None,
    target: str | None, q: str | None, cursor: str | None, limit: int,
    project_ids: Sequence[str] | None = None,
    show_dismissed: bool = False,
    excluded_project_ids: Sequence[str] | None = None,
) -> tuple[list[dict[str, Any]], str | None]:
    if limit <= 0 or limit > 200:
        raise ValueError("limit must be between 1 and 200")
    if project_id is not None and project_ids is not None:
        raise ValueError("Cannot filter by both project and repo")
    if q is not None and len(q) > MAX_SEARCH_LENGTH:
        raise ValueError(f"q must be at most {MAX_SEARCH_LENGTH} characters")
    decoded_cursor = decode_cursor(cursor) if cursor else None
    id_list: list[str] | None = None
    if project_ids is not None:
        id_list = list(project_ids)
        if not id_list:
            return [], None
    clauses: list[str] = []
    params: list[Any] = []
    if not show_dismissed:
        clauses.append("j.dismissed = 0")
    if excluded_project_ids:
        excluded_list = list(dict.fromkeys(excluded_project_ids))
        placeholders = ", ".join("?" for _ in excluded_list)
        clauses.append(f"j.project_id NOT IN ({placeholders})")
        params.extend(excluded_list)
    for column, value in (("j.state", state), ("j.project_id", project_id), ("j.agent", agent), (_TARGET, target)):
        if value is not None:
            clauses.append(f"{column} = ?")
            params.append(value)
    if id_list is not None:
        placeholders = ", ".join("?" for _ in id_list)
        clauses.append(f"j.project_id IN ({placeholders})")
        params.extend(id_list)
    if q:
        escaped = q.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
        pattern = f"%{escaped}%"
        clauses.append(
            "(" + " OR ".join(f"{col} LIKE ? ESCAPE '\\' COLLATE NOCASE" for col in _SEARCH_COLUMNS) + ")"
        )
        params.extend([pattern] * len(_SEARCH_COLUMNS))
    if decoded_cursor is not None:
        created_at, cursor_id = decoded_cursor
        clauses.append("(j.created_at < ? OR (j.created_at = ? AND j.id < ?))")
        params.extend([created_at, created_at, cursor_id])
    sql = (
        f"SELECT j.id, j.state, j.project_id, COALESCE(p.root, '') AS project_root, j.agent, j.profile, "
        f"{_TARGET} AS target, {_EFFECTIVE_REASONING} AS effective_reasoning, "
        "j.session, j.from_job, j.failure_kind, j.dismissed, j.created_at, j.updated_at, j.owner, "
        f"{TITLE_COLUMNS} "
        f"FROM jobs j LEFT JOIN projects p ON j.project_id = p.id{TITLE_JOINS}"
        + (" WHERE " + " AND ".join(clauses) if clauses else "")
        + " ORDER BY j.created_at DESC, j.id DESC LIMIT ?"
    )
    rows = conn.execute(sql, (*params, limit + 1)).fetchall()
    has_more = len(rows) > limit
    page = rows[:limit]
    next_cursor = encode_cursor(page[-1]["created_at"], page[-1]["id"]) if has_more and page else None
    return [_summary(row) for row in page], next_cursor


def _summary(row: sqlite3.Row) -> dict[str, Any]:
    item = with_title(dict(row))
    item["dismissed"] = bool(item["dismissed"])
    item["host"] = item.pop("owner") == "host"
    return item


def filter_options(conn: sqlite3.Connection) -> dict[str, Any]:
    return {
        "states": [row[0] for row in conn.execute("SELECT DISTINCT state FROM jobs ORDER BY state")],
        "projects": [
            {"id": row["id"], "root": row["root"]}
            for row in conn.execute(
                "SELECT DISTINCT p.id, p.root FROM jobs j JOIN projects p ON j.project_id = p.id ORDER BY p.root, p.id"
            )
        ],
        "agents": [
            row[0] for row in conn.execute("SELECT DISTINCT agent FROM jobs WHERE agent != '' ORDER BY agent")
        ],
        "targets": [
            row[0] for row in conn.execute("SELECT DISTINCT target FROM attempts WHERE target != '' ORDER BY target")
        ],
    }


def detail(conn: sqlite3.Connection, job_id: str) -> dict[str, Any] | None:
    row = conn.execute(
        f"SELECT j.*, {DERIVED}, COALESCE(p.root, '') AS project_root, {TITLE_COLUMNS} "
        f"FROM jobs j LEFT JOIN projects p ON j.project_id = p.id{TITLE_JOINS} WHERE j.id = ?",
        (job_id,),
    ).fetchone()
    return with_title(dict(row)) if row else None


@writes
def prune(
    conn: sqlite3.Connection, *, content_before: str, rows_before: str, remove: Callable[[str], None],
) -> Pruned:
    """Two-tier retention: delete terminal jobs last updated before `rows_before`; null the content of those before
    `content_before`. `remove` deletes a job's files and treats a missing file as removed; a job whose `remove`
    raises OSError keeps its row and `content_pruned=0`, so the next sweep retries it."""
    pruned = Pruned()
    expired = [row["id"] for row in conn.execute(
        f"SELECT id FROM jobs WHERE state IN ({_TERMINAL_SQL}) AND updated_at < ?", (*_TERMINAL, rows_before))]
    pruned.rows = [job_id for job_id in expired if _removed(remove, job_id)]
    conn.executemany("DELETE FROM jobs WHERE id=?", [(job_id,) for job_id in pruned.rows])
    stale = [row["id"] for row in conn.execute(
        f"SELECT id FROM jobs WHERE state IN ({_TERMINAL_SQL}) AND updated_at < ? AND content_pruned=0",
        (*_TERMINAL, content_before))]
    pruned.content = [job_id for job_id in stale if _removed(remove, job_id)]
    conn.executemany(
        "UPDATE jobs SET prompt=NULL, result=NULL, content_pruned=1 WHERE id=?", [(job_id,) for job_id in pruned.content]
    )
    conn.executemany(
        "UPDATE attempts SET steps=NULL WHERE job_id=?", [(job_id,) for job_id in pruned.content]
    )
    return pruned


def _removed(remove: Callable[[str], None], job_id: str) -> bool:
    try:
        remove(job_id)
    except OSError:
        return False
    return True
