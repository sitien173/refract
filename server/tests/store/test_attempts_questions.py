"""Question compare-and-set and attempt rows."""

from __future__ import annotations

import sqlite3

import pytest

from refract.store import attempts, boards, jobs, questions, schema
from refract.store.database import Database
from refract.store.pool import Pool


@pytest.fixture
def conn(tmp_path):
    path = tmp_path / "refract.db"
    schema.initialize(path)
    pool = Pool(path)
    connection = pool.connection
    jobs.upsert_project(connection, "p", "/p")
    jobs.create(connection, job_id="j", project_id="p", agent="advise", profile="prof",
                prompt="hello", plan_json="{}", session="s")
    connection.commit()
    yield connection
    pool.close()


def test_question_answer_is_compare_and_set(conn):
    question_id = questions.ask(conn, "j", "which file?")
    assert questions.get(conn, question_id)["state"] == "open"
    assert questions.answer(conn, question_id, "a.py") is True
    assert questions.answer(conn, question_id, "b.py") is False
    row = questions.get(conn, question_id)
    assert (row["state"], row["answer"], row["answered_at"] is not None) == ("answered", "a.py", True)


def test_expire_only_moves_open_questions(conn):
    open_id = questions.ask(conn, "j", "one")
    answered_id = questions.ask(conn, "j", "two")
    questions.answer(conn, answered_id, "yes")
    assert questions.expire_open(conn, "j") == 1
    assert questions.get(conn, open_id)["state"] == "expired"
    assert questions.get(conn, answered_id)["state"] == "answered"
    assert questions.answer(conn, open_id, "late") is False


def test_open_question_for_job_lists_only_open(conn):
    first = questions.ask(conn, "j", "one")
    questions.answer(conn, first, "x")
    second = questions.ask(conn, "j", "two")
    assert [row["id"] for row in questions.open_for_job(conn, "j")] == [second]


def test_questions_and_attempts_cascade_with_job(conn):
    attempts.begin(conn, "j", "t1")
    questions.ask(conn, "j", "q")
    conn.execute("DELETE FROM jobs WHERE id='j'")
    assert attempts.for_job(conn, "j") == []
    assert conn.execute("SELECT COUNT(*) FROM questions").fetchone()[0] == 0


def test_attempt_seq_is_unique_per_job(conn):
    attempts.begin(conn, "j", "t1")
    with pytest.raises(sqlite3.IntegrityError):
        conn.execute("INSERT INTO attempts(job_id, seq, reason, target, state, started_at) "
                     "VALUES ('j', 1, 'retry', 't', 'running', 'x')")


def test_attempt_backend_comes_from_the_job_plan(conn):
    conn.execute("""UPDATE jobs SET plan_json='{"targets": [{"id": "t1", "backend": "codex"}]}' WHERE id='j'""")
    attempts.begin(conn, "j", "t1")
    attempts.begin(conn, "j", "unknown")
    assert [row["backend"] for row in attempts.for_job(conn, "j")] == ["codex", ""]


@pytest.mark.parametrize(("new_session", "stored"), [(True, 1), (False, 0), (None, None)])
def test_begin_with_reason_stores_the_new_session_flag(conn, new_session, stored):
    attempts.begin_with_reason(conn, "j", "t1", "initial", new_session=new_session)
    assert [row["new_session"] for row in attempts.for_job(conn, "j")] == [stored]


def test_begin_with_reason_defaults_new_session_to_null(conn):
    attempts.begin_with_reason(conn, "j", "t1", "initial")
    assert attempts.for_job(conn, "j")[0]["new_session"] is None


def test_attempts_record_the_worker_session_and_keep_it_out_of_the_wait_format(conn):
    first = attempts.begin_with_reason(conn, "j", "t1", "initial")
    attempts.record_session(conn, first, "")
    attempts.begin_with_reason(conn, "j", "t1", "resume", backend_session_id="sess-1")
    assert [row["backend_session_id"] for row in attempts.for_job(conn, "j")] == [None, "sess-1"]
    attempts.record_session(conn, first, "sess-0")
    rows = attempts.for_job(conn, "j")
    assert [row["backend_session_id"] for row in rows] == ["sess-0", "sess-1"]
    assert "backend_session_id" not in attempts.serialize(rows[0])
    assert attempts.latest_session(rows) == "sess-1"
    assert attempts.latest_session([{"backend_session_id": "a"}, {"backend_session_id": None}]) == "a"
    assert attempts.latest_session([]) is None


def test_padding_and_plain_begin_rows_keep_new_session_null(conn):
    jobs.start(conn, "j")
    attempts.begin(conn, "j", "t1")
    jobs.finish(conn, "j", "succeeded", result="ok", target="t1", attempts=3, replay_safe=True)
    assert [row["new_session"] for row in attempts.for_job(conn, "j")] == [None, None, None]


def test_database_begin_attempt_stores_the_new_session_flag(tmp_path):
    database = Database(tmp_path / "refract.db")
    try:
        database.upsert_project(project_id="p", root="/p")
        database.create_job(job_id="a", project_id="p", agent="advise", profile="prof",
                            prompt="hello", plan_json="{}", session="s")
        database.start_job("a")
        first = database.begin_attempt("a", "t1", "initial", new_session=True)
        assert first is not None
        database.finish_attempt(first, "failed", failure_kind="transient", replay_safe=True)
        database.begin_attempt("a", "t1", "resume", new_session=False)
        with database._pool.transaction() as c:
            rows = attempts.for_job(c, "a")
        assert [row["new_session"] for row in rows] == [1, 0]
    finally:
        database.close()


def test_earlier_attempts_default_to_not_replay_safe_and_keep_recorded_evidence(conn):
    jobs.start(conn, "j")
    attempts.begin(conn, "j", "t1")
    attempts.mark_replay_safe(conn, "j", True)
    attempts.begin(conn, "j", "t2")
    attempts.begin(conn, "j", "t3")
    jobs.finish(conn, "j", "succeeded", result="ok", target="t3", attempts=5, replay_safe=True)
    rows = attempts.for_job(conn, "j")
    assert [(r["seq"], r["target"], r["replay_safe"]) for r in rows] == [
        (1, "t1", 1), (2, "t2", 0), (3, "t3", 0), (4, "t3", 0), (5, "t3", 1),
    ]


def test_finishing_an_attempt_expires_its_open_questions_only(tmp_path):
    database = Database(tmp_path / "refract.db")
    try:
        database.upsert_project(project_id="p", root="/p")
        for job_id in ("a", "b"):
            database.create_job(job_id=job_id, project_id="p", agent="advise", profile="prof",
                                prompt="hello", plan_json="{}", session="s")
            database.start_job(job_id)
        first = database.begin_attempt("a", "t1", "initial")
        database.begin_attempt("b", "t1", "initial")
        expiring = database.ask_question("a", "which file?")
        other = database.ask_question("b", "which dir?")
        assert first is not None and expiring is not None and other is not None

        database.finish_attempt(first, "failed", failure_kind="transient", replay_safe=False)

        assert database.question(expiring)["state"] == "expired"
        assert database.question(other)["state"] == "open"
    finally:
        database.close()


def test_finishing_an_attempt_keeps_its_answered_questions(tmp_path):
    database = Database(tmp_path / "refract.db")
    try:
        database.upsert_project(project_id="p", root="/p")
        database.create_job(job_id="a", project_id="p", agent="advise", profile="prof",
                            prompt="hello", plan_json="{}", session="s")
        database.start_job("a")
        attempt = database.begin_attempt("a", "t1", "initial")
        question = database.ask_question("a", "proceed?")
        assert attempt is not None and question is not None
        assert database.answer_question(question, "yes") is True

        database.finish_attempt(attempt, "failed", failure_kind="transient", replay_safe=False)

        assert database.question(question)["state"] == "answered"
    finally:
        database.close()


@pytest.fixture
def board(conn):
    board = boards.create(conn, "p", "wave", [{"number": 1, "title": "One", "files": ["one"], "depends_on": []}])
    jobs.create(conn, job_id="b", project_id="p", agent="worker", profile="prof", prompt="x", plan_json="{}",
                session="wave", board_id=board.id, phase=1)
    jobs.start(conn, "b")
    return board


def posts_of(conn, board, kind):
    return boards.list_posts(conn, board.id, kind=kind)


def test_question_of_a_board_job_adds_a_question_post_without_mentions(conn, board):
    questions.ask_if_none_open(conn, "b", "which file?")
    [post] = posts_of(conn, board, "question")
    assert (post.author_kind, post.author_job_id, post.phase, post.body, post.mentions) == (
        "job", "b", 1, "which file?", (),
    )


def test_question_and_its_post_commit_together(conn, board):
    conn.execute("""CREATE TRIGGER reject_post BEFORE INSERT ON posts
                    BEGIN SELECT RAISE(ABORT, 'post rejected'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="post rejected"):
        questions.ask_if_none_open(conn, "b", "which file?")
    assert conn.execute("SELECT COUNT(*) FROM questions").fetchone()[0] == 0


def test_a_second_open_question_adds_no_second_post(conn, board):
    assert questions.ask_if_none_open(conn, "b", "one") is not None
    assert questions.ask_if_none_open(conn, "b", "two") is None
    assert [post.body for post in posts_of(conn, board, "question")] == ["one"]


def test_question_post_hides_secrets(conn, board):
    questions.ask_if_none_open(conn, "b", "use api_key=abc123 now")
    assert [post.body for post in posts_of(conn, board, "question")] == ["use api_key=[REDACTED] now"]


@pytest.mark.parametrize("author", ["coordinator", "user"])
def test_answer_of_a_board_job_adds_an_answer_post_that_mentions_the_job(conn, board, author):
    question_id = questions.ask_if_none_open(conn, "b", "which file?")
    assert questions.answer(conn, question_id, "a.py", author) is True
    [post] = posts_of(conn, board, "answer")
    assert (post.author_kind, post.author_job_id, post.phase, post.body, post.mentions) == (
        author, None, 1, "a.py", ("job:b",),
    )


def test_answer_author_defaults_to_the_coordinator(conn, board):
    question_id = questions.ask_if_none_open(conn, "b", "which file?")
    questions.answer(conn, question_id, "a.py")
    assert [post.author_kind for post in posts_of(conn, board, "answer")] == ["coordinator"]


def test_a_lost_answer_race_adds_no_second_post(conn, board):
    question_id = questions.ask_if_none_open(conn, "b", "which file?")
    assert questions.answer(conn, question_id, "a.py") is True
    assert questions.answer(conn, question_id, "b.py", "user") is False
    assert [post.body for post in posts_of(conn, board, "answer")] == ["a.py"]


def test_expired_question_gets_no_answer_post(conn, board):
    question_id = questions.ask_if_none_open(conn, "b", "which file?")
    assert questions.expire(conn, question_id) is True
    assert questions.answer(conn, question_id, "late") is False
    assert posts_of(conn, board, "answer") == []
    assert len(posts_of(conn, board, "question")) == 1


def test_answer_and_its_post_commit_together(conn, board):
    question_id = questions.ask_if_none_open(conn, "b", "which file?")
    conn.commit()
    conn.execute("""CREATE TRIGGER reject_post BEFORE INSERT ON posts
                    BEGIN SELECT RAISE(ABORT, 'post rejected'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="post rejected"):
        questions.answer(conn, question_id, "a.py")
    assert questions.get(conn, question_id)["state"] == "open"


def test_job_without_a_board_adds_no_question_or_answer_post(conn):
    jobs.start(conn, "j")
    question_id = questions.ask_if_none_open(conn, "j", "which file?")
    assert questions.answer(conn, question_id, "a.py") is True
    assert conn.execute("SELECT COUNT(*) FROM posts").fetchone()[0] == 0
