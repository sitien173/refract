"""Phase workspaces and dependency pull records for parallel workspace plans."""

from __future__ import annotations

import sqlite3
import uuid
from dataclasses import dataclass
from typing import Literal

from refract.models import OrchestrationError
from refract.store.board_schema import WORKSPACE_STATES
from refract.store.pool import writes
from refract.store.schema_support import utc_now

WorkspaceState = Literal["creating", "ready", "failed", "removing", "removed"]


@dataclass(frozen=True, slots=True)
class WorkspaceView:
    id: str
    board_id: str
    phase: int
    root: str
    base_checkpoint: str
    state: WorkspaceState
    created_at: str
    updated_at: str


@dataclass(frozen=True, slots=True)
class StalePull:
    consumer_phase: int
    producer_phase: int
    pulled_checkpoint: str
    latest_handoff: str


def _invalid(message: str, next_action: str) -> OrchestrationError:
    return OrchestrationError(message, code="invalid_request", next_action=next_action)


def _check_state(state: str) -> None:
    if state not in WORKSPACE_STATES:
        raise _invalid(
            f"Workspace state {state!r} is invalid.",
            f"Use one of {', '.join(WORKSPACE_STATES)}.",
        )


def _workspace_view(row: sqlite3.Row) -> WorkspaceView:
    return WorkspaceView(
        id=row["id"],
        board_id=row["board_id"],
        phase=row["phase"],
        root=row["root"],
        base_checkpoint=row["base_checkpoint"],
        state=row["state"],
        created_at=row["created_at"],
        updated_at=row["updated_at"],
    )


@writes
def create(
    conn: sqlite3.Connection,
    board_id: str,
    phase: int,
    root: str,
    base_checkpoint: str,
) -> WorkspaceView:
    workspace_id = str(uuid.uuid4())
    now = utc_now()
    conn.execute(
        "INSERT INTO workspaces("
        "id, board_id, phase, root, base_checkpoint, state, created_at, updated_at"
        ") VALUES (?, ?, ?, ?, ?, 'creating', ?, ?)",
        (workspace_id, board_id, phase, root, base_checkpoint, now, now),
    )
    row = conn.execute("SELECT * FROM workspaces WHERE id=?", (workspace_id,)).fetchone()
    return _workspace_view(row)


def get(conn: sqlite3.Connection, board_id: str, phase: int) -> WorkspaceView | None:
    row = conn.execute(
        "SELECT * FROM workspaces WHERE board_id=? AND phase=?",
        (board_id, phase),
    ).fetchone()
    return _workspace_view(row) if row else None


def list_workspaces(
    conn: sqlite3.Connection,
    state: WorkspaceState | None = None,
) -> list[WorkspaceView]:
    if state is None:
        rows = conn.execute("SELECT * FROM workspaces ORDER BY created_at, rowid").fetchall()
    else:
        _check_state(state)
        rows = conn.execute(
            "SELECT * FROM workspaces WHERE state=? ORDER BY created_at, rowid",
            (state,),
        ).fetchall()
    return [_workspace_view(row) for row in rows]


@writes
def set_state(conn: sqlite3.Connection, workspace_id: str, state: WorkspaceState) -> None:
    _check_state(state)
    cursor = conn.execute(
        "UPDATE workspaces SET state=?, updated_at=? WHERE id=?",
        (state, utc_now(), workspace_id),
    )
    if cursor.rowcount == 0:
        raise _invalid(
            f"Workspace {workspace_id!r} does not exist.",
            "Pass a workspace ID from the store.",
        )


@writes
def set_base(conn: sqlite3.Connection, workspace_id: str, base_checkpoint: str) -> None:
    cursor = conn.execute(
        "UPDATE workspaces SET base_checkpoint=?, updated_at=? WHERE id=?",
        (base_checkpoint, utc_now(), workspace_id),
    )
    if cursor.rowcount == 0:
        raise _invalid(
            f"Workspace {workspace_id!r} does not exist.",
            "Pass a workspace ID from the store.",
        )


@writes
def add_pull(
    conn: sqlite3.Connection,
    board_id: str,
    consumer_phase: int,
    producer_phase: int,
    checkpoint_id: str,
) -> None:
    conn.execute(
        "INSERT INTO pulls(board_id, consumer_phase, producer_phase, checkpoint_id, created_at) "
        "VALUES (?, ?, ?, ?, ?) "
        "ON CONFLICT(board_id, consumer_phase, producer_phase) DO UPDATE SET "
        "checkpoint_id=excluded.checkpoint_id, created_at=excluded.created_at",
        (board_id, consumer_phase, producer_phase, checkpoint_id, utc_now()),
    )


def phase_has_active_job(conn: sqlite3.Connection, board_id: str, phase: int) -> bool:
    row = conn.execute(
        "SELECT 1 FROM jobs WHERE board_id=? AND phase=? AND state IN ('queued', 'running') LIMIT 1", (board_id, phase),
    ).fetchone()
    return row is not None


def stale_pulls(conn: sqlite3.Connection, board_id: str) -> list[StalePull]:
    """Return pulls whose producer phase has a newer checkpoint labeled `handoff`."""
    rows = conn.execute(
        "SELECT p.consumer_phase, p.producer_phase, "
        "p.checkpoint_id AS pulled_checkpoint, latest.id AS latest_handoff "
        "FROM pulls p "
        "JOIN checkpoints pulled ON pulled.id = p.checkpoint_id AND pulled.board_id = p.board_id "
        "JOIN checkpoints latest ON latest.rowid = ("
        "    SELECT h.rowid FROM checkpoints h "
        "    WHERE h.board_id = p.board_id AND h.phase = p.producer_phase AND h.label = 'handoff' "
        "    ORDER BY h.created_at DESC, h.rowid DESC LIMIT 1"
        ") "
        "WHERE p.board_id = ? "
        "AND (latest.created_at > pulled.created_at "
        "     OR (latest.created_at = pulled.created_at AND latest.rowid > pulled.rowid)) "
        "ORDER BY p.consumer_phase, p.producer_phase",
        (board_id,),
    ).fetchall()
    return [
        StalePull(
            consumer_phase=row["consumer_phase"],
            producer_phase=row["producer_phase"],
            pulled_checkpoint=row["pulled_checkpoint"],
            latest_handoff=row["latest_handoff"],
        )
        for row in rows
    ]
