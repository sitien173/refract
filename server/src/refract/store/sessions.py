"""Sticky target routes and per-target backend session IDs."""

from __future__ import annotations

import sqlite3

from refract.store.pool import writes
from refract.store.schema import utc_now


def phase_session(session: str, phase: int | None) -> str:
    """Return ``<session>:phase:<phase>`` for board phase jobs, or ``session`` unchanged."""
    if phase is None:
        return session
    return f"{session}:phase:{phase}"


def sticky_target(conn: sqlite3.Connection, project_id: str, session: str, agent: str) -> str:
    row = conn.execute(
        "SELECT sticky_target FROM session_routes WHERE project_id=? AND session=? AND agent=?",
        (project_id, session, agent),
    ).fetchone()
    return row["sticky_target"] if row else ""


@writes
def set_sticky_target(conn: sqlite3.Connection, project_id: str, session: str, agent: str, target: str) -> None:
    conn.execute(
        """INSERT INTO session_routes(project_id, session, agent, sticky_target, updated_at) VALUES (?, ?, ?, ?, ?)
           ON CONFLICT(project_id, session, agent) DO UPDATE SET
           sticky_target=excluded.sticky_target, updated_at=excluded.updated_at""",
        (project_id, session, agent, target, utc_now()),
    )


def backend_session(conn: sqlite3.Connection, project_id: str, session: str, agent: str, target_key: str) -> str:
    row = conn.execute(
        "SELECT backend_session_id FROM backend_sessions WHERE project_id=? AND session=? AND agent=? AND target_key=?",
        (project_id, session, agent, target_key),
    ).fetchone()
    return row["backend_session_id"] if row else ""


@writes
def store_backend_session(
    conn: sqlite3.Connection, project_id: str, session: str, agent: str, target_key: str,
    backend_session_id: str, *, clear: bool = False,
) -> None:
    """Upsert one target's backend session; `clear` first drops every target's session for this route."""
    if clear:
        conn.execute(
            "DELETE FROM backend_sessions WHERE project_id=? AND session=? AND agent=?",
            (project_id, session, agent),
        )
    if backend_session_id:
        conn.execute(
            """INSERT INTO backend_sessions(project_id, session, agent, target_key, backend_session_id, updated_at)
               VALUES (?, ?, ?, ?, ?, ?)
               ON CONFLICT(project_id, session, agent, target_key) DO UPDATE SET
               backend_session_id=excluded.backend_session_id, updated_at=excluded.updated_at""",
            (project_id, session, agent, target_key, backend_session_id, utc_now()),
        )
