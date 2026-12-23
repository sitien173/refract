"""Workspace and pull store accessors, checkpoint source, and stale pull detection."""

from __future__ import annotations

import sqlite3
from pathlib import Path

import pytest

from refract.models import OrchestrationError
from refract.store.database import Database

PHASES = [
    {"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []},
    {"number": 2, "title": "API", "files": ["src/api.py"], "depends_on": [1]},
    {"number": 3, "title": "CLI", "files": ["src/cli.py"], "depends_on": [1]},
]


@pytest.fixture
def db(tmp_path: Path):
    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="p1", root="/repo")
    try:
        yield database
    finally:
        database.close()


def test_create_read_filter_and_update_workspace_state(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    assert db.workspace(board.id, 1) is None
    assert db.workspaces() == []

    first = db.create_workspace(board.id, 1, "/home/ws/aaa", "cp-base-1")
    second = db.create_workspace(board.id, 2, "/home/ws/bbb", "cp-base-2")

    assert (first.board_id, first.phase, first.root, first.base_checkpoint, first.state) == (
        board.id, 1, "/home/ws/aaa", "cp-base-1", "creating",
    )
    assert first.id and first.created_at and first.updated_at
    assert db.workspace(board.id, 1) == first
    assert db.workspace(board.id, 3) is None
    assert db.workspaces() == [first, second]
    assert db.workspaces(state="creating") == [first, second]
    assert db.workspaces(state="ready") == []

    db.set_workspace_state(first.id, "ready")
    updated = db.workspace(board.id, 1)
    assert updated is not None
    assert updated.state == "ready"
    assert db.workspaces(state="ready") == [updated]
    assert db.workspaces(state="creating") == [second]

    for state in ("failed", "removing", "removed"):
        db.set_workspace_state(first.id, state)
        current = db.workspace(board.id, 1)
        assert current is not None and current.state == state


def test_create_workspace_enforces_unique_board_and_phase(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    db.create_workspace(board.id, 1, "/home/ws/aaa", "cp-base-1")
    with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
        db.create_workspace(board.id, 1, "/home/ws/bbb", "cp-base-2")


def test_workspace_methods_reject_invalid_state_and_missing_workspace(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    created = db.create_workspace(board.id, 1, "/home/ws/aaa", "cp-base-1")

    with pytest.raises(OrchestrationError) as raised:
        db.set_workspace_state(created.id, "bogus")  # type: ignore[arg-type]
    assert raised.value.code == "invalid_request"

    with pytest.raises(OrchestrationError) as raised:
        db.set_workspace_state("missing-id", "ready")
    assert raised.value.code == "invalid_request"

    with pytest.raises(OrchestrationError) as raised:
        db.workspaces(state="bogus")  # type: ignore[arg-type]
    assert raised.value.code == "invalid_request"


def test_add_pull_records_and_updates_latest_checkpoint_for_consumer_producer_pair(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    db.add_pull(board.id, 2, 1, "cp-1")
    rows = db._connection.execute(
        "SELECT board_id, consumer_phase, producer_phase, checkpoint_id, created_at FROM pulls ORDER BY consumer_phase, producer_phase"
    ).fetchall()
    assert [(r["board_id"], r["consumer_phase"], r["producer_phase"], r["checkpoint_id"]) for r in rows] == [
        (board.id, 2, 1, "cp-1"),
    ]
    assert rows[0]["created_at"]

    db.add_pull(board.id, 2, 1, "cp-2")
    rows = db._connection.execute(
        "SELECT consumer_phase, producer_phase, checkpoint_id FROM pulls ORDER BY consumer_phase, producer_phase"
    ).fetchall()
    assert [(r["consumer_phase"], r["producer_phase"], r["checkpoint_id"]) for r in rows] == [
        (2, 1, "cp-2"),
    ]


def test_add_checkpoint_defaults_source_to_checkout_persists_workspace_and_rejects_invalid(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    checkout = db.add_checkpoint(board.id, phase=1, label="base", manifest_sha="a" * 64, files=1, bytes_=2)
    workspace = db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="b" * 64, files=2, bytes_=4, source="workspace",
    )

    assert checkout.source == "checkout"
    assert workspace.source == "workspace"
    assert db.checkpoint(checkout.id) == checkout
    assert db.checkpoint(workspace.id) == workspace
    assert [item.source for item in db.checkpoints(board.id)] == ["checkout", "workspace"]

    with pytest.raises(OrchestrationError) as raised:
        db.add_checkpoint(
            board.id, phase=1, label="bad", manifest_sha="c" * 64, files=0, bytes_=0,
            source="other",  # type: ignore[arg-type]
        )
    assert raised.value.code == "invalid_request"


def test_add_checkpoint_stores_the_path_scope_and_reads_a_missing_scope_as_none(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    scoped = db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="a" * 64, files=1, bytes_=1, source="workspace",
        paths=["src", "docs/guide.md"],
    )
    empty = db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="b" * 64, files=0, bytes_=0, source="workspace", paths=[],
    )
    unscoped = db.add_checkpoint(board.id, phase=1, label="base", manifest_sha="c" * 64, files=1, bytes_=1)

    assert scoped.paths == ("src", "docs/guide.md")
    assert empty.paths == ()
    assert unscoped.paths is None
    assert [db.checkpoint(item.id).paths for item in (scoped, empty, unscoped)] == [("src", "docs/guide.md"), (), None]


def test_stale_pulls_reports_only_pulls_with_a_newer_handoff_for_the_same_board_and_producer(
    db: Database, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from refract.store.workspaces import StalePull

    board = db.create_board("p1", "plan", PHASES)
    other = db.create_board("p1", "other", PHASES)
    # Tie timestamps so rowid ordering is exercised explicitly.
    monkeypatch.setattr("refract.store.boards.utc_now", lambda: "2026-12-22T00:00:00+00:00")

    base = db.add_checkpoint(board.id, phase=1, label="base", manifest_sha="0" * 64, files=1, bytes_=1)
    assert db.stale_pulls(board.id) == []

    # Pulling before any handoff checkpoint exists is not stale until a handoff appears.
    db.add_pull(board.id, 2, 1, base.id)
    assert db.stale_pulls(board.id) == []

    h1 = db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="1" * 64, files=1, bytes_=1, source="workspace",
    )
    assert db.stale_pulls(board.id) == [StalePull(2, 1, base.id, h1.id)]

    db.add_pull(board.id, 2, 1, h1.id)
    db.add_pull(board.id, 3, 1, h1.id)
    assert db.stale_pulls(board.id) == []

    # A newer non-handoff checkpoint does not make the pull stale.
    db.add_checkpoint(
        board.id, phase=1, label="candidate", manifest_sha="2" * 64, files=1, bytes_=1, source="workspace",
    )
    assert db.stale_pulls(board.id) == []

    # A newer handoff on another board does not affect this board.
    db.add_checkpoint(
        other.id, phase=1, label="handoff", manifest_sha="3" * 64, files=1, bytes_=1, source="workspace",
    )
    assert db.stale_pulls(board.id) == []

    # Two newer handoffs: stale_pulls reports the latest one for each consumer, ordered deterministically.
    db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="4" * 64, files=1, bytes_=1, source="workspace",
    )
    h3 = db.add_checkpoint(
        board.id, phase=1, label="handoff", manifest_sha="5" * 64, files=1, bytes_=1, source="workspace",
    )
    assert db.stale_pulls(board.id) == [
        StalePull(2, 1, h1.id, h3.id),
        StalePull(3, 1, h1.id, h3.id),
    ]

    db.add_pull(board.id, 2, 1, h3.id)
    assert db.stale_pulls(board.id) == [StalePull(3, 1, h1.id, h3.id)]


def test_store_accepts_handoff_post_waiting_and_accepted_phase_statuses(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    post = db.add_post(
        board.id, phase=1, author_kind="job", author_job_id=None,
        kind="handoff",
        body="snapshot ready", mentions=["phase:2", "role:coordinator"],
    )
    assert post.kind == "handoff"
    board = db.update_phase(board.id, board.revision, 2, {"status": "waiting"})
    assert board.phases[1].status == "waiting"
    board = db.update_phase(board.id, board.revision, 1, {"status": "accepted"})
    assert board.phases[0].status == "accepted"

