"""Post headers and the phase journal, read from stored board data only."""

from __future__ import annotations

import sqlite3
from collections.abc import Sequence
from typing import Any

from refract.models import OrchestrationError
from refract.store import boards
from refract.store.attempts import TOKEN_COLUMNS
from refract.store.boards import PhaseView, PostView
from refract.store.job_titles import TITLE_COLUMNS, TITLE_JOINS, with_title

FIRST_LINE_BYTES = 160
_PAGE = 500
_LAST_ATTEMPT = "SELECT a2.id FROM attempts a2 WHERE a2.job_id = j.id ORDER BY a2.seq DESC LIMIT 1"
_LAST_SESSION = (
    "SELECT a3.backend_session_id FROM attempts a3 WHERE a3.job_id = j.id AND a3.backend_session_id IS NOT NULL "
    "ORDER BY a3.seq DESC LIMIT 1"
)


def first_line(body: str) -> str:
    """The first non-empty line of body, cut to at most FIRST_LINE_BYTES UTF-8 bytes on a character boundary."""
    for line in body.splitlines():
        text = line.strip()
        if text:
            return text.encode("utf-8")[:FIRST_LINE_BYTES].decode("utf-8", errors="ignore")
    return ""


def post_header(post: PostView) -> dict[str, Any]:
    """A post without its body: identity, author, mentions, size in UTF-8 bytes, and the first line."""
    return {
        "id": post.id, "phase": post.phase, "kind": post.kind, "author_kind": post.author_kind,
        "author_job_id": post.author_job_id, "mentions": list(post.mentions), "created_at": post.created_at,
        "size_bytes": len(post.body.encode("utf-8")), "first_line": first_line(post.body),
    }


def posts_by_id(conn: sqlite3.Connection, board_id: str, ids: Sequence[int]) -> list[PostView]:
    """The posts of the board with these IDs, in ID order; an ID that is not on the board is left out."""
    found: list[PostView] = []
    for post_id in sorted(set(ids)):
        [*page] = boards.list_posts(conn, board_id, after=post_id - 1, limit=1)
        if page and page[0].id == post_id:
            found.append(page[0])
    return found



def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def _phase_row(row: PhaseView, claims: Sequence[str]) -> dict[str, Any]:
    return {
        "number": row.number, "title": row.title, "status": row.status, "summary": row.summary,
        "spec_status": row.spec_status, "quality_status": row.quality_status,
        "base_checkpoint": row.base_checkpoint, "impl_checkpoint": row.impl_checkpoint,
        "impl_job": row.impl_job, "review_job": row.review_job, "files": list(row.files),
        "depends_on": list(row.depends_on), "claims": list(claims), "updated_at": row.updated_at,
    }


def _jobs(conn: sqlite3.Connection, board_id: str, phase: int) -> list[dict[str, Any]]:
    """Each job bound to the phase; target, model, and tokens come from its last attempt, null before one exists."""
    token_columns = ", ".join(f"a.{column} AS {key}" for key, column in TOKEN_COLUMNS)
    rows = conn.execute(
        f"SELECT j.id, j.agent, j.state, j.started_at, j.finished_at, a.target, a.model, {token_columns} "
        f"FROM jobs j LEFT JOIN attempts a ON a.id = ({_LAST_ATTEMPT}) "
        # rowid keeps insert order when a coarse clock gives two jobs the same created_at.
        "WHERE j.board_id=? AND j.phase=? ORDER BY j.created_at, j.rowid",
        (board_id, phase),
    ).fetchall()
    return [
        {
            "id": row["id"], "agent": row["agent"], "state": row["state"], "target": row["target"],
            "model": row["model"], "started_at": row["started_at"], "finished_at": row["finished_at"],
            "tokens": {key: row[key] for key, _column in TOKEN_COLUMNS},
        }
        for row in rows
    ]


def board_jobs(conn: sqlite3.Connection, board_id: str) -> list[dict[str, Any]]:
    """Each job bound to the board in creation order, with its phase and title; target and model come from its last
    attempt, and `backend_session_id` from its newest attempt that recorded a worker CLI session."""
    rows = conn.execute(
        "SELECT j.id, j.phase, j.agent, j.state, j.failure_kind, j.created_at, j.started_at, j.finished_at, j.updated_at, "
        f"a.target, a.model, ({_LAST_SESSION}) AS backend_session_id, {TITLE_COLUMNS} "
        f"FROM jobs j LEFT JOIN attempts a ON a.id = ({_LAST_ATTEMPT}){TITLE_JOINS} "
        "WHERE j.board_id=? ORDER BY j.created_at, j.rowid",
        (board_id,),
    ).fetchall()
    return [with_title(dict(row)) for row in rows]


def _post_headers(conn: sqlite3.Connection, board_id: str, phase: int) -> list[dict[str, Any]]:
    headers: list[dict[str, Any]] = []
    after = 0
    while page := boards.list_posts(conn, board_id, phase=phase, after=after, limit=_PAGE):
        headers.extend(post_header(post) for post in page)
        after = page[-1].id
    return headers


def phase_journal(conn: sqlite3.Connection, board_id: str, phase: int) -> dict[str, Any]:
    """The phase row, each job of the phase, and the phase post headers in ID order; no value is derived or invented."""
    board = boards.get_by_id(conn, board_id)
    if board is None:
        raise _invalid("Board does not exist.", "List boards with board_read.")
    row = next((item for item in board.phases if item.number == phase), None)
    if row is None:
        raise _invalid(f"Phase {phase} does not exist on this board.", "Pass a phase number from board_read.")
    return {
        "phase": _phase_row(row, board.claims.get(phase, ())),
        "jobs": _jobs(conn, board_id, phase),
        "posts": _post_headers(conn, board_id, phase),
    }
