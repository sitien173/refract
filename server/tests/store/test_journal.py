"""Phase journal: the phase row, its jobs, and its post headers, all from stored data."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from refract.models import OrchestrationError
from refract.store.database import Database
from refract.store.journal import FIRST_LINE_BYTES, first_line, post_header

PHASES = [
    {"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []},
    {"number": 2, "title": "Tools", "files": ["src/tools/"], "depends_on": [1]},
]
PHASE_KEYS = {
    "number", "title", "status", "summary", "spec_status", "quality_status", "base_checkpoint", "impl_checkpoint",
    "impl_job", "review_job", "files", "depends_on", "claims", "updated_at",
}
JOB_KEYS = {"id", "agent", "state", "target", "model", "started_at", "finished_at", "tokens"}
TOKEN_KEYS = {"context_used", "context_window", "input", "output", "cache_read", "cache_write"}
HEADER_KEYS = {"id", "phase", "kind", "author_kind", "author_job_id", "mentions", "created_at", "size_bytes", "first_line"}


@pytest.fixture
def db(tmp_path: Path):
    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="p1", root="/repo")
    try:
        yield database
    finally:
        database.close()


def _external(db: Database, board_id: str, job_id: str, phase: int, *, finish: bool = True) -> None:
    db.create_job(
        job_id=job_id, project_id="p1", agent="worker", profile="p", prompt="x", plan_json="{}", session="s",
        board_id=board_id, phase=phase,
    )
    assert db.start_job(job_id)
    if finish:
        db.begin_attempt(job_id, "cc/sonnet", "initial")
        db.finish_job(
            job_id, "succeeded", text="reply", target="cc/sonnet", model="sonnet-4",
            tokens={"input": 10, "output": 20, "cache_read": 3, "cache_write": 4, "context_used": 30, "context_window": 200},
        )


def test_phase_journal_returns_the_stored_phase_row_with_claims_and_checkpoint_ids(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    base = db.add_checkpoint(board.id, phase=1, label="base", manifest_sha="a" * 64, files=1, bytes_=1)
    worker = db.add_checkpoint(board.id, phase=1, label="candidate", manifest_sha="b" * 64, files=1, bytes_=1)
    db.update_phase(board.id, 1, 1, {
        "status": "done", "summary": "Store landed", "spec_status": "PASS", "quality_status": "PASS_WITH_DEBT",
        "base_checkpoint": base.id, "impl_checkpoint": worker.id, "impl_job": "job-i", "review_job": "job-r",
    })
    db.set_claims(board.id, 2, {1: ["src/store.py", "src/db/"], 2: ["docs"]}, casefold=False)
    journal = db.phase_journal(board.id, 1)
    assert set(journal) == {"phase", "jobs", "posts"}
    phase = journal["phase"]
    assert set(phase) == PHASE_KEYS
    assert (phase["number"], phase["title"], phase["status"], phase["summary"]) == (1, "Store", "done", "Store landed")
    assert (phase["spec_status"], phase["quality_status"]) == ("PASS", "PASS_WITH_DEBT")
    assert (phase["base_checkpoint"], phase["impl_checkpoint"]) == (base.id, worker.id)
    assert (phase["impl_job"], phase["review_job"]) == ("job-i", "job-r")
    assert (phase["files"], phase["depends_on"], phase["claims"]) == (["src/store.py"], [], ["src/db", "src/store.py"])
    assert db.phase_journal(board.id, 2)["phase"]["claims"] == ["docs"]
    assert json.loads(json.dumps(journal)) == journal


def test_phase_journal_invents_no_status_for_a_phase_that_has_not_started(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    journal = db.phase_journal(board.id, 2)
    phase = journal["phase"]
    assert (phase["status"], phase["summary"], phase["spec_status"], phase["quality_status"]) == ("todo", None, None, None)
    assert (phase["base_checkpoint"], phase["impl_checkpoint"], phase["impl_job"], phase["review_job"]) == (None,) * 4
    assert (journal["jobs"], journal["posts"]) == ([], [])


def test_phase_journal_lists_jobs_with_the_same_created_at_in_insert_order(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    for job_id in ("job-b", "job-a", "job-c"):
        db.create_job(
            job_id=job_id, project_id="p1", agent="worker", profile="p", prompt="x", plan_json="{}", session="s",
            board_id=board.id, phase=1,
        )
    # A coarse clock gives every job the same created_at, and the IDs do not sort in insert order.
    with db._connection:
        db._connection.execute("UPDATE jobs SET created_at='2026-12-21T00:00:00.000000Z'")
    assert [job["id"] for job in db.phase_journal(board.id, 1)["jobs"]] == ["job-b", "job-a", "job-c"]


def test_phase_journal_lists_each_job_of_the_phase_with_its_last_attempt(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    other = db.create_board("p1", "other", PHASES)
    _external(db, board.id, "job-ext", 1)
    db.create_job(
        job_id="job-queued", project_id="p1", agent="review", profile="p", prompt="x", plan_json="{}", session="s",
        board_id=board.id, phase=1,
    )
    db.open_host_job(
        job_id="job-host", project_id="p1", agent="worker", session="s", prompt="x", plan_json="{}",
        board_id=board.id, phase=1, model="sonnet",
    )
    db.finish_host_job("job-host", "failed", error="stopped")
    _external(db, board.id, "job-phase-two", 2)
    _external(db, other.id, "job-other-board", 1)
    db.create_job(job_id="job-no-board", project_id="p1", agent="worker", profile="p", prompt="x", plan_json="{}", session="s")
    jobs = db.phase_journal(board.id, 1)["jobs"]
    assert [job["id"] for job in jobs] == ["job-ext", "job-queued", "job-host"]
    assert all(set(job) == JOB_KEYS and set(job["tokens"]) == TOKEN_KEYS for job in jobs)
    external, queued, host = jobs
    assert (external["agent"], external["state"], external["target"], external["model"]) == ("worker", "succeeded", "cc/sonnet", "sonnet-4")
    assert external["started_at"] and external["finished_at"]
    assert external["tokens"] == {
        "context_used": 30, "context_window": 200, "input": 10, "output": 20, "cache_read": 3, "cache_write": 4,
    }
    assert (queued["state"], queued["target"], queued["model"], queued["started_at"], queued["finished_at"]) == (
        "queued", None, None, None, None,
    )
    assert set(queued["tokens"].values()) == {None}
    assert (host["state"], host["target"], host["model"]) == ("failed", "host", "sonnet")
    assert host["started_at"] and host["finished_at"]
    assert set(host["tokens"].values()) == {None}


def test_phase_journal_lists_the_phase_post_headers_in_id_order(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    first = db.add_post(
        board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body="# Phase 1\nDo it.",
        mentions=["role:worker"],
    )
    db.add_post(board.id, phase=2, author_kind="coordinator", author_job_id=None, kind="prompt", body="other phase", mentions=[])
    db.add_post(board.id, phase=None, author_kind="coordinator", author_job_id=None, kind="decision", body="whole board", mentions=[])
    note = db.add_post(board.id, phase=1, author_kind="job", author_job_id="job-ext", kind="note", body="é" * 100, mentions=["phase:2"])
    _external(db, board.id, "job-ext", 1)
    posts = db.phase_journal(board.id, 1)["posts"]
    result = db.posts(board.id, kind="result")[0]
    assert [post["id"] for post in posts] == [first.id, note.id, result.id]
    assert all(set(post) == HEADER_KEYS for post in posts)
    assert posts[0] == post_header(first)
    assert (posts[0]["first_line"], posts[0]["size_bytes"], posts[0]["mentions"]) == ("# Phase 1", 16, ["role:worker"])
    assert (posts[1]["author_kind"], posts[1]["author_job_id"], posts[1]["size_bytes"]) == ("job", "job-ext", 200)
    assert (posts[2]["kind"], posts[2]["author_job_id"], posts[2]["first_line"]) == ("result", "job-ext", "reply")


def test_phase_journal_rejects_an_unknown_phase_or_board(db: Database) -> None:
    board = db.create_board("p1", "wave", PHASES)
    for board_id, phase in ((board.id, 9), ("missing", 1)):
        with pytest.raises(OrchestrationError) as raised:
            db.phase_journal(board_id, phase)
        assert raised.value.code == "invalid_request"
        assert raised.value.next_action


def test_first_line_skips_blank_lines_and_cuts_on_a_character_boundary() -> None:
    assert first_line("") == first_line("  \n\t\n") == ""
    assert first_line("\n\n  head  \nbody") == "head"
    assert first_line("é" * 200) == "é" * (FIRST_LINE_BYTES // 2)
    assert len(first_line("😀" * 100).encode("utf-8")) == FIRST_LINE_BYTES
