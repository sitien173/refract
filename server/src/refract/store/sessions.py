"""Sticky target routes, per-target backend session IDs, and the session keys of board phase jobs."""

from __future__ import annotations

import sqlite3
from collections.abc import Mapping
from typing import Any

from refract.store.pool import writes
from refract.store.schema import utc_now


def phase_session(session: str, phase: int | None) -> str:
    """Return ``<session>:phase:<phase>`` for board phase jobs, or ``session`` unchanged."""
    if phase is None:
        return session
    return f"{session}:phase:{phase}"


def plan_session(slug: str) -> str:
    """Return ``<slug>:phase:*``, the one session key that sequential phase jobs of a long-lived plan share."""
    return f"{slug}:phase:*"


def resolve_session_key(slug: str, phase: int | None, state: Mapping[str, Any]) -> str | None:
    """Return the session key that a new job of board phase `phase` stores, from the board `state`.

    A job without a phase stores no key. A phase gets its own key `<slug>:phase:<N>` when the state key `session`
    is `fresh`, when `parallel` is `workspaces` (a CLI session must not move between workspace directories), or
    when the phase is in a `wave` of more than one phase (those phases run at the same time). Otherwise the
    phase shares the plan key `<slug>:phase:*`, so sequential phases continue one worker session.
    """
    if phase is None:
        return None
    if state.get("session") == "fresh" or state.get("parallel") == "workspaces":
        return phase_session(slug, phase)
    wave = state.get("wave")
    if isinstance(wave, list) and len(wave) > 1 and str(phase) in {str(item) for item in wave}:
        return phase_session(slug, phase)
    return plan_session(slug)


def job_session_key(record: Mapping[str, Any]) -> str:
    """Return the session key that a job runs under; a job without a stored key uses `phase_session`."""
    return record.get("session_key") or phase_session(str(record["session"]), record.get("phase"))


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
