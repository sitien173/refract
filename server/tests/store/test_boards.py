"""Board store: create, state revisions, phases, claims, posts, mentions, read cursors, and checkpoints."""

from __future__ import annotations

import uuid
from pathlib import Path

import pytest

from refract.models import OrchestrationError
from refract.store.boards import ClaimConflict
from refract.store.database import Database

PHASES = [
    {"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []},
    {"number": 2, "title": "Tools", "files": ["src/tools/"], "depends_on": [1]},
    {"number": 3, "title": "Docs", "files": ["README.md"], "depends_on": [2]},
]


@pytest.fixture
def db(tmp_path: Path):
    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="p1", root="/repo")
    database.upsert_project(project_id="p2", root="/other")
    try:
        yield database
    finally:
        database.close()


def test_create_reads_and_lists_a_board(db: Database) -> None:
    board = db.create_board("p1", "swarm-board", PHASES)
    assert (board.slug, board.status, board.revision, board.state) == ("swarm-board", "ACTIVE", 1, {})
    assert [(phase.number, phase.title, phase.files, phase.depends_on, phase.status) for phase in board.phases] == [
        (1, "Store", ("src/store.py",), (), "todo"),
        (2, "Tools", ("src/tools",), (1,), "todo"),
        (3, "Docs", ("README.md",), (2,), "todo"),
    ]
    assert db.board("p1", "swarm-board") == board
    assert db.board_by_id(board.id) == board
    assert db.board("p2", "swarm-board") is None
    assert [item.id for item in db.boards("p1")] == [board.id]
    assert db.boards("p2") == []
    assert [item.id for item in db.boards()] == [board.id]


@pytest.mark.parametrize("slug", ["Swarm", "a_b", "", "-x", "x" * 65])
def test_create_rejects_an_invalid_slug(db: Database, slug: str) -> None:
    with pytest.raises(OrchestrationError) as raised:
        db.create_board("p1", slug, PHASES)
    assert raised.value.code == "invalid_request"


@pytest.mark.parametrize(
    "phases",
    [
        [{"number": 1}, {"number": 1}],
        [{"number": 0}],
        [{"number": 1, "depends_on": [2]}],
        [{"number": 1, "depends_on": [1]}],
        [{"number": 1, "files": ["../outside"]}],
        [{"number": 1, "files": ["/abs/path"]}],
    ],
    ids=["duplicate", "zero", "unknown-dependency", "self-dependency", "parent", "absolute"],
)
def test_create_rejects_invalid_phases(db: Database, phases: list[dict]) -> None:
    with pytest.raises(OrchestrationError) as raised:
        db.create_board("p1", "plan", phases)
    assert raised.value.code == "invalid_request"
    assert db.boards() == []


def test_create_rejects_a_duplicate_slug_in_the_same_project_only(db: Database) -> None:
    db.create_board("p1", "plan", PHASES)
    with pytest.raises(OrchestrationError) as raised:
        db.create_board("p1", "plan", PHASES)
    assert raised.value.code == "invalid_state"
    assert db.create_board("p2", "plan", PHASES).slug == "plan"


def test_state_writes_check_and_increment_the_revision(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    updated = db.write_board_state(board.id, 1, status="BLOCKED", state={"next_action": "Answer"})
    assert (updated.revision, updated.status, updated.state) == (2, "BLOCKED", {"next_action": "Answer"})
    with pytest.raises(OrchestrationError) as raised:
        db.write_board_state(board.id, 1, status="DONE")
    assert raised.value.code == "invalid_state"
    assert "board_read" in raised.value.next_action
    current = db.board_by_id(board.id)
    assert current is not None
    assert (current.revision, current.status) == (2, "BLOCKED")
    with pytest.raises(OrchestrationError):
        db.write_board_state(board.id, 2, status="PAUSED")  # type: ignore[arg-type]  # invalid on purpose


def test_update_phase_sets_fields_and_rejects_unknown_ones(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    updated = db.update_phase(board.id, 1, 1, {"status": "implementing", "impl_job": "job-1", "base_checkpoint": "cp-1"})
    phase = updated.phases[0]
    assert (phase.status, phase.impl_job, phase.base_checkpoint, updated.revision) == ("implementing", "job-1", "cp-1", 2)
    for fields in ({"status": "lost"}, {"owner": "me"}):
        with pytest.raises(OrchestrationError) as raised:
            db.update_phase(board.id, 2, 1, fields)
        assert raised.value.code == "invalid_request"
    with pytest.raises(OrchestrationError):
        db.update_phase(board.id, 2, 9, {"status": "done"})
    current = db.board_by_id(board.id)
    assert current is not None and current.revision == 2


def test_claims_reject_exact_prefix_and_other_board_overlaps_and_write_nothing(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    other = db.create_board("p1", "other", [{"number": 1}])
    board = db.set_claims(board.id, 1, {1: ["src/store.py"], 2: ["src/tools"]}, casefold=False)
    assert board.claims == {1: ("src/store.py",), 2: ("src/tools",)}
    cases = [
        (board.id, board.revision, {3: ["src/store.py"]}, 1),
        (board.id, board.revision, {3: ["src"]}, None),
        (board.id, board.revision, {3: ["src/tools/a.py"]}, 2),
        (other.id, other.revision, {1: ["./src/tools/b.py"]}, 2),
        (board.id, board.revision, {3: ["docs/a.md"], 1: ["docs"]}, 3),
    ]
    for board_id, revision, claims, phase in cases:
        with pytest.raises(ClaimConflict) as raised:
            db.set_claims(board_id, revision, claims, casefold=False)
        assert raised.value.code == "invalid_request"
        if phase is not None:
            assert raised.value.phase == phase
    after = db.board_by_id(board.id)
    assert after is not None and after.claims == board.claims and after.revision == board.revision


def test_claims_compare_whole_segments_and_case_when_casefold(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    board = db.set_claims(board.id, 1, {1: ["src/a"]}, casefold=False)
    board = db.set_claims(board.id, board.revision, {2: ["src/ab.py", "SRC/A"]}, casefold=False)
    assert board.claims[2] == ("SRC/A", "src/ab.py")
    with pytest.raises(ClaimConflict):
        db.set_claims(board.id, board.revision, {3: ["Src/A/x.py"]}, casefold=True)


def test_set_claims_replaces_a_phase_and_release_frees_paths(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    board = db.set_claims(board.id, 1, {1: ["a.py"]}, casefold=False)
    board = db.set_claims(board.id, board.revision, {1: ["b.py"]}, casefold=False)
    assert board.claims == {1: ("b.py",)}
    board = db.release_claims(board.id, board.revision, 1)
    assert board.claims == {}
    board = db.set_claims(board.id, board.revision, {2: ["b.py"]}, casefold=False)
    assert board.claims == {2: ("b.py",)}


def test_posts_are_append_only_with_mentions_paging_and_filters(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    first = db.add_post(board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body="Do it", mentions=[])
    second = db.add_post(
        board.id, phase=1, author_kind="job", author_job_id="job-1", kind="message", body="Ping",
        mentions=["phase:2", "role:review", "phase:2"],
    )
    third = db.add_post(board.id, phase=2, author_kind="job", author_job_id="job-2", kind="note", body="Note", mentions=["all"])
    assert second.mentions == ("phase:2", "role:review")
    assert [post.id for post in db.posts(board.id)] == [first.id, second.id, third.id]
    assert [post.id for post in db.posts(board.id, after=first.id, limit=1)] == [second.id]
    assert [post.id for post in db.posts(board.id, phase=2)] == [third.id]
    assert [post.id for post in db.posts(board.id, mention_targets=["phase:2", "all"])] == [second.id, third.id]
    assert db.posts(board.id, mention_targets=[]) == []
    assert db.last_post(board.id, phase=1, kind="prompt") == first
    assert db.last_post(board.id, phase=2, kind="prompt") is None
    assert not hasattr(db, "update_post") and not hasattr(db, "delete_post")


@pytest.mark.parametrize(
    ("kwargs", "message"),
    [
        ({"kind": "chat"}, "kind"),
        ({"body": "   "}, "empty"),
        ({"phase": 9}, "Phase 9"),
        ({"mentions": ["phase:9"]}, "unknown phase"),
        ({"mentions": ["user:bob"]}, "invalid"),
    ],
)
def test_add_post_rejects_invalid_input(db: Database, kwargs: dict, message: str) -> None:
    board = db.create_board("p1", "plan", PHASES)
    args = {"phase": 1, "author_kind": "job", "author_job_id": "j", "kind": "note", "body": "x", "mentions": [], **kwargs}
    with pytest.raises(OrchestrationError) as raised:
        db.add_post(board.id, **args)
    assert raised.value.code == "invalid_request"
    assert message in str(raised.value)
    assert db.posts(board.id) == []


def test_read_cursor_only_moves_forward(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    assert db.last_read(board.id, "job:1") == 0
    db.mark_read(board.id, "job:1", 5)
    db.mark_read(board.id, "job:1", 3)
    assert db.last_read(board.id, "job:1") == 5
    assert db.last_read(board.id, "job:2") == 0


def test_checkpoint_rows(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    base = db.add_checkpoint(board.id, phase=None, label="base", manifest_sha="a" * 64, files=3, bytes_=10)
    phase = db.add_checkpoint(board.id, phase=1, label="accepted", manifest_sha="b" * 64, files=4, bytes_=12)
    assert db.checkpoint(base.id) == base
    assert db.checkpoint("missing") is None
    assert [item.id for item in db.checkpoints(board.id)] == [base.id, phase.id]
    assert (phase.phase, phase.label, phase.files, phase.bytes) == (1, "accepted", 4, 12)


def test_checkpoints_keep_insert_order_when_timestamps_tie(db: Database, monkeypatch: pytest.MonkeyPatch) -> None:
    board = db.create_board("p1", "plan", PHASES)
    # A coarse clock gives every row the same created_at, and the IDs sort in reverse insert order.
    monkeypatch.setattr("refract.store.boards.utc_now", lambda: "2026-12-20T00:00:00+00:00")
    ids = iter([uuid.UUID(int=3), uuid.UUID(int=2), uuid.UUID(int=1)])
    monkeypatch.setattr("refract.store.boards.uuid.uuid4", lambda: next(ids))
    added = [
        db.add_checkpoint(board.id, phase=None, label=label, manifest_sha="a" * 64, files=1, bytes_=1)
        for label in ("base", "candidate", "final")
    ]
    assert [item.id for item in db.checkpoints(board.id)] == [item.id for item in added]


def test_debt_rows_list_in_id_order_and_each_write_bumps_the_revision(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    assert db.debt(board.id) == []
    board = db.add_debt(board.id, board.revision, phase=2, item="Second phase", owner="user")
    assert board.revision == 2
    board = db.add_debt(board.id, board.revision, phase=1, item="First phase", owner="coordinator")
    assert board.revision == 3
    debt = db.debt(board.id)
    assert [(row.id, row.board_id, row.phase, row.item, row.owner) for row in debt] == [
        (debt[0].id, board.id, 2, "Second phase", "user"),
        (debt[1].id, board.id, 1, "First phase", "coordinator"),
    ]
    assert debt[0].id < debt[1].id
    assert all(row.created_at for row in debt)
    board = db.remove_debt(board.id, board.revision, debt[0].id)
    assert board.revision == 4
    assert db.debt(board.id) == [debt[1]]
    assert db.board_by_id(board.id) == board


def test_debt_rows_belong_to_their_board(db: Database) -> None:
    first = db.create_board("p1", "plan", PHASES)
    second = db.create_board("p1", "other", PHASES)
    first = db.add_debt(first.id, first.revision, phase=1, item="One", owner="user")
    second = db.add_debt(second.id, second.revision, phase=1, item="Two", owner="user")
    assert [row.item for row in db.debt(first.id)] == ["One"]
    assert [row.item for row in db.debt(second.id)] == ["Two"]
    with pytest.raises(OrchestrationError) as raised:
        db.remove_debt(first.id, first.revision, db.debt(second.id)[0].id)
    assert raised.value.code == "invalid_request"
    assert len(db.debt(second.id)) == 1


def test_debt_writes_reject_a_stale_revision_and_change_nothing(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    added = db.add_debt(board.id, board.revision, phase=1, item="Keep", owner="user")
    for call in (
        lambda: db.add_debt(board.id, board.revision, phase=1, item="Late", owner="user"),
        lambda: db.remove_debt(board.id, board.revision, db.debt(board.id)[0].id),
    ):
        with pytest.raises(OrchestrationError) as raised:
            call()
        assert raised.value.code == "invalid_state"
    assert [row.item for row in db.debt(board.id)] == ["Keep"]
    assert db.board_by_id(board.id).revision == added.revision


@pytest.mark.parametrize(
    ("kwargs", "message"),
    [
        ({"phase": 9}, "Phase 9"),
        ({"item": "  "}, "item"),
        ({"owner": ""}, "owner"),
    ],
)
def test_add_debt_rejects_invalid_input_without_a_revision_bump(db: Database, kwargs: dict, message: str) -> None:
    board = db.create_board("p1", "plan", PHASES)
    args = {"phase": 1, "item": "Debt", "owner": "user", **kwargs}
    with pytest.raises(OrchestrationError) as raised:
        db.add_debt(board.id, board.revision, **args)
    assert raised.value.code == "invalid_request"
    assert message in str(raised.value)
    assert db.debt(board.id) == []
    assert db.board_by_id(board.id).revision == board.revision


def test_remove_debt_rejects_an_unknown_row_without_a_revision_bump(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    with pytest.raises(OrchestrationError) as raised:
        db.remove_debt(board.id, board.revision, 99)
    assert raised.value.code == "invalid_request"
    assert db.board_by_id(board.id).revision == board.revision


def test_update_phase_sets_summary_and_review_statuses(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    assert [(phase.summary, phase.spec_status, phase.quality_status) for phase in board.phases] == [(None, None, None)] * 3
    board = db.update_phase(
        board.id, board.revision, 1,
        {"status": "done", "summary": "Store landed", "spec_status": "PASS", "quality_status": "PASS_WITH_DEBT"},
    )
    assert board.revision == 2
    first, second, _ = board.phases
    assert (first.status, first.summary, first.spec_status, first.quality_status) == ("done", "Store landed", "PASS", "PASS_WITH_DEBT")
    assert (second.summary, second.spec_status, second.quality_status) == (None, None, None)
    board = db.update_phase(board.id, board.revision, 1, {"quality_status": "FAIL", "spec_status": None})
    first = board.phases[0]
    assert (first.summary, first.spec_status, first.quality_status) == ("Store landed", None, "FAIL")
    assert db.board_by_id(board.id) == board


@pytest.mark.parametrize(
    ("fields", "message"),
    [
        ({"spec_status": "pass"}, "spec_status 'pass' is invalid"),
        ({"quality_status": "DONE"}, "quality_status 'DONE' is invalid"),
        ({"spec_status": ""}, "spec_status '' is invalid"),
        ({"summary": 5}, "summary must be a string"),
        ({"summary": ["x"]}, "summary must be a string"),
    ],
)
def test_update_phase_rejects_a_bad_summary_or_status(db: Database, fields: dict, message: str) -> None:
    board = db.create_board("p1", "plan", PHASES)
    with pytest.raises(OrchestrationError) as raised:
        db.update_phase(board.id, board.revision, 1, fields)
    assert raised.value.code == "invalid_request"
    assert message in str(raised.value)
    assert db.board_by_id(board.id) == board


def test_the_store_accepts_the_result_question_and_answer_post_kinds(db: Database) -> None:
    board = db.create_board("p1", "plan", PHASES)
    for kind in ("result", "question", "answer"):
        post = db.add_post(board.id, phase=1, author_kind="job", author_job_id=None, kind=kind, body="x", mentions=[])
        assert post.kind == kind
