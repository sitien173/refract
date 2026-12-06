from __future__ import annotations

import json
import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

import pytest

from refract.store.database import Database
from refract.store import schema


def table_columns(database: Database, table: str) -> set[str]:
    return {
        row["name"]
        for row in database._connection.execute("SELECT name FROM pragma_table_info(?)", (table,))
    }


@pytest.mark.parametrize("failure", ["connection", "schema"])
def test_initialization_failure_closes_connection(tmp_path, monkeypatch, failure) -> None:
    real_connect = sqlite3.connect
    opened = []

    class FailingConnection(sqlite3.Connection):
        def execute(self, statement, *args, **kwargs):
            if failure == "connection" and statement == "PRAGMA journal_mode=WAL":
                raise sqlite3.OperationalError("connection setup failed")
            return super().execute(statement, *args, **kwargs)

        def executescript(self, script):
            if failure == "schema":
                raise sqlite3.OperationalError("schema setup failed")
            return super().executescript(script)

    def track_connection(*args, **kwargs):
        connection = real_connect(*args, factory=FailingConnection, **kwargs)
        opened.append(connection)
        return connection

    monkeypatch.setattr(sqlite3, "connect", track_connection)
    with pytest.raises(sqlite3.OperationalError, match="setup failed"):
        Database(tmp_path / "refract.db")

    assert len(opened) == 1
    with pytest.raises(sqlite3.ProgrammingError, match="closed"):
        opened[0].execute("SELECT 1")


def test_create_job_persists_fresh_flag(tmp_path) -> None:
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="proj", root="/proj")
    database.create_job(
        job_id="standard-job",
        project_id=project.id,
        agent="consult",
        profile="balanced",
        prompt="question",
        plan_json="{}",
        session="consult",
    )
    database.create_job(
        job_id="fresh-job",
        project_id=project.id,
        agent="consult",
        profile="balanced",
        prompt="question",
        plan_json="{}",
        session="consult",
        fresh=True,
    )
    standard_record = database.job_record("standard-job")
    fresh_record = database.job_record("fresh-job")
    assert standard_record
    assert standard_record["fresh"] == 0
    assert fresh_record
    assert fresh_record["fresh"] == 1
    database.close()


def test_jobs_load_with_one_query(tmp_path) -> None:
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(
        project_id="project", root="/project"
    )
    for job_id in ("first", "second"):
        database.create_job(
            job_id=job_id,
            project_id=project.id,
            agent="consult",
            profile="balanced",
            prompt=job_id,
            plan_json="{}",
            session="consult",
        )
    statements: list[str] = []
    database._connection.set_trace_callback(statements.append)

    jobs = database.jobs(project.id)

    database._connection.set_trace_callback(None)
    assert {job.id for job in jobs} == {"first", "second"}
    assert len([statement for statement in statements if statement.startswith("SELECT")]) == 1
    database.close()


def test_job_overview_bounds_terminal_jobs_and_uses_project_index(tmp_path) -> None:
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    for index in range(14):
        job_id = f"job-{index:02d}"
        database.create_job(
            job_id=job_id, project_id=project.id, agent="consult", profile="balanced",
            prompt=job_id, plan_json="{}", session="consult",
        )
        if index >= 2:
            database.finish_job(job_id, "succeeded")

    active, recent, more_recent = database.job_overview(project.id, recent_limit=10)

    assert {record["id"] for record in active} == {"job-00", "job-01"}
    assert [record["id"] for record in recent] == [f"job-{index:02d}" for index in range(13, 3, -1)]
    assert more_recent == 2
    plan = database._connection.execute(
        "EXPLAIN QUERY PLAN SELECT * FROM jobs WHERE project_id=? ORDER BY updated_at DESC", ("project",)
    ).fetchall()
    assert any("jobs_project_idx" in row["detail"] for row in plan)
    database.close()


def test_fresh_success_clears_multiple_stale_sessions_and_preserves_unrelated(tmp_path) -> None:
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="job", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json="{}", session="stream-1",
    )
    database.start_job("job")

    database.store_session(
        project_id=project.id, session="stream-1", agent="implement",
        target_key="primary-key", backend_session_id="stale-sess-1",
    )
    database.store_session(
        project_id=project.id, session="stream-1", agent="implement",
        target_key="secondary-key", backend_session_id="stale-sess-2",
    )
    database.store_session(
        project_id=project.id, session="stream-2", agent="review",
        target_key="primary-key", backend_session_id="unrelated-sess",
    )

    assert database.session(project.id, "stream-1", "implement", "primary-key") == "stale-sess-1"
    assert database.session(project.id, "stream-1", "implement", "secondary-key") == "stale-sess-2"
    assert database.session(project.id, "stream-2", "review", "primary-key") == "unrelated-sess"

    database.finish_fresh_job_success(
        job_id="job",
        project_id=project.id,
        session="stream-1",
        agent="implement",
        target="primary",
        target_key="primary-key",
        backend_session_id="replacement-sess",
        text="done",
    )

    assert database.session(project.id, "stream-1", "implement", "primary-key") == "replacement-sess"
    assert database.session(project.id, "stream-1", "implement", "secondary-key") == ""

    rows = database._connection.execute(
        "SELECT target_key, backend_session_id FROM backend_sessions WHERE project_id=? AND session=? AND agent=?",
        (project.id, "stream-1", "implement"),
    ).fetchall()
    assert [tuple(row) for row in rows] == [("primary-key", "replacement-sess")]

    assert database.session(project.id, "stream-2", "review", "primary-key") == "unrelated-sess"
    attempt = database._connection.execute("SELECT state, backend, reason FROM attempts WHERE job_id='job'").fetchall()
    assert [tuple(row) for row in attempt] == [("succeeded", "", "initial")]
    database.close()



def test_second_terminal_write_changes_nothing_and_reports_the_loss(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="terminal", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json='{"targets":[{"id":"target","backend":"codex"}]}', session="s",
    )

    assert database.finish_job("terminal", "failed", target="target", model="first", error="old") is True
    assert database.finish_job("terminal", "succeeded", target="target", model="second", tokens={"input": 7}) is False

    rows = database._connection.execute("SELECT * FROM attempts WHERE job_id='terminal'").fetchall()
    assert len(rows) == 1
    assert (rows[0]["state"], rows[0]["model"], rows[0]["backend"], rows[0]["tok_input"]) == (
        "failed", "first", "codex", None,
    )
    assert database.job_record("terminal")["state"] == "failed"
    database.close()


def test_fresh_success_writes_complete_attempt_row(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="fresh-metrics", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json='{"targets":[{"id":"target","backend":"claude"}]}',
        session="s", fresh=True,
    )

    database.finish_fresh_job_success(
        job_id="fresh-metrics", project_id=project.id, session="s", agent="implement",
        target="target", target_key="target-key", backend_session_id="backend-session",
        text="done", model="model-x", tokens={"input": 11, "output": 3},
    )

    row = database._connection.execute("SELECT * FROM attempts WHERE job_id='fresh-metrics'").fetchone()
    assert row is not None
    assert (row["state"], row["target"], row["backend"], row["model"], row["tok_input"], row["tok_output"]) == (
        "succeeded", "target", "claude", "model-x", 11, 3,
    )
    database.close()


def test_empty_or_malformed_execution_plan_writes_unassigned_backend(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    for job_id, plan in (("empty-plan", "{}"), ("malformed-plan", "not json")):
        database.create_job(
            job_id=job_id, project_id=project.id, agent="implement", profile="balanced",
            prompt="p", plan_json=plan, session=job_id,
        )
        database.finish_job(job_id, "failed", target="target")
        row = database._connection.execute(
            "SELECT state, backend FROM attempts WHERE job_id=?", (job_id,),
        ).fetchone()
        assert tuple(row) == ("failed", "")
    database.close()


def test_non_string_backend_in_plan_still_persists_terminal_job_with_empty_backend(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="bad-backend", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json='{"targets":[{"id":"target","backend":{"bad":"value"}}]}',
        session="s",
    )
    database.start_job("bad-backend")

    database.finish_job("bad-backend", "failed", target="target")

    assert database.job_record("bad-backend")["state"] == "failed"
    row = database._connection.execute(
        "SELECT state, backend FROM attempts WHERE job_id='bad-backend'"
    ).fetchone()
    assert tuple(row) == ("failed", "")
    database.close()


def test_interrupt_active_jobs_interrupts_running_jobs_and_their_open_attempts(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    for job_id in ("running-a", "running-b", "queued"):
        database.create_job(
            job_id=job_id, project_id=project.id, agent="implement", profile="balanced",
            prompt="p", plan_json="{}", session=job_id,
        )
    database.start_job("running-a")
    database.start_job("running-b")
    database.record_job_target("running-a", "target")

    interrupted = database.interrupt_active_jobs()

    assert {row["id"] for row in interrupted} == {"running-a", "running-b"}
    assert database.job_record("queued")["state"] == "queued"
    for job_id in ("running-a", "running-b"):
        job = database.job_record(job_id)
        assert job["state"] == "interrupted"
        assert job["finished_at"] == job["updated_at"]
    rows = database._connection.execute("SELECT job_id, state FROM attempts").fetchall()
    assert [tuple(row) for row in rows] == [("running-a", "interrupted")]
    database.close()


def test_attempt_write_failure_rolls_back_terminal_job_update(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="rollback", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json="{}", session="s",
    )
    database.start_job("rollback")
    database._connection.execute(
        "CREATE TRIGGER fail_attempt BEFORE INSERT ON attempts BEGIN SELECT RAISE(ABORT, 'attempt insert failed'); END"
    )

    with pytest.raises(sqlite3.DatabaseError, match="attempt insert failed"):
        database.finish_job("rollback", "failed", target="target")

    assert database.job_record("rollback")["state"] == "running"
    database.close()


def test_probe_claim_is_atomic_and_failure_cooldown_caps(tmp_path) -> None:
    path = tmp_path / "refract.db"
    db = Database(path)
    expired = "2000-01-01T00:00:00+00:00"
    with db._connection:
        db._connection.execute("INSERT INTO target_health(target_id,circuit_open_until,cooldown_s) VALUES ('t',?,60)", (expired,))
    db.close()

    def claim(job: int) -> bool:
        connection = Database(path)
        try:
            return connection.claim_target_probe("t", str(job), "2026-01-01T00:00:00+00:00")
        finally:
            connection.close()

    with ThreadPoolExecutor(max_workers=20) as pool:
        claims = list(pool.map(claim, range(20)))
    assert sum(claims) == 1
    db = Database(path)
    assert db.target_health("t")["probe_job_id"] in {str(i) for i in range(20)}
    db.record_target_failure("t", threshold=3, base_cooldown_s=60, max_cooldown_s=100, failed_probe=True)
    assert db.target_health("t")["cooldown_s"] == 100
    db.record_target_success("t", base_cooldown_s=60)
    health = db.target_health("t")
    assert health["consecutive_failures"] == 0
    assert health["circuit_open_until"] == ""
    assert health["probe_job_id"] == ""
    assert health["cooldown_s"] == 60
    db.close()


def test_failure_threshold_and_immediate_open(tmp_path) -> None:
    db = Database(tmp_path / "refract.db")
    for _ in range(2):
        assert db.record_target_failure("retry", threshold=3, base_cooldown_s=60, max_cooldown_s=300) < 3
    assert db.target_health("retry")["circuit_open_until"] == ""
    db.record_target_failure("retry", threshold=3, base_cooldown_s=60, max_cooldown_s=300)
    assert db.target_health("retry")["circuit_open_until"]
    db.record_target_failure("fatal", threshold=3, base_cooldown_s=60, max_cooldown_s=300, immediate=True)
    assert db.target_health("fatal")["circuit_open_until"]
    db.close()


def test_cursor_roundtrip_and_validation() -> None:
    from refract.store.jobs import decode_cursor, encode_cursor

    cursor = encode_cursor("2026-11-05T10:00:00+00:00", "job-123")
    assert isinstance(cursor, str)
    created_at, job_id = decode_cursor(cursor)
    assert created_at == "2026-11-05T10:00:00+00:00"
    assert job_id == "job-123"

    with pytest.raises(ValueError, match="Invalid cursor"):
        decode_cursor("not-base64-json")

    with pytest.raises(ValueError, match="Invalid cursor"):
        decode_cursor("")


def test_job_summaries_reads_no_result_files(tmp_path, monkeypatch) -> None:
    from pathlib import Path

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="proj", root="/proj")
    db.create_job(
        job_id="job-1",
        project_id=project.id,
        agent="consult",
        profile="balanced",
        prompt="hello",
        plan_json="{}",
        session="sess",
    )

    def explode(*args, **kwargs):
        raise RuntimeError("result_path read! List query must not read result files.")

    monkeypatch.setattr(Database, "result_path", explode)
    monkeypatch.setattr(Path, "read_text", explode)

    summaries, next_cursor = db.job_summaries()
    assert len(summaries) == 1
    assert summaries[0]["id"] == "job-1"
    assert summaries[0]["project_root"] == "/proj"
    assert next_cursor is None
    db.close()


def test_job_summaries_filters_and_pagination(tmp_path) -> None:
    db = Database(tmp_path / "refract.db")
    p1 = db.upsert_project(project_id="p1", root="/root1")
    p2 = db.upsert_project(project_id="p2", root="/root2")

    # Insert 5 jobs with distinct timestamps and attributes
    now = "2026-11-05T12:00:0"
    for i in range(5):
        job_id = f"job_test_{i}"
        db.create_job(
            job_id=job_id,
            project_id=p1.id if i < 3 else p2.id,
            agent="workflow-a" if i % 2 == 0 else "workflow-b",
            profile="balanced",
            prompt=f"prompt {i}",
            plan_json="{}",
            session="sess",
        )
        # Update created_at so ordering is deterministic
        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET created_at=?, state=? WHERE id=?",
                (f"{now}{i}+00:00", "running" if i == 0 else "succeeded", job_id),
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) "
                "VALUES (?, 1, 'initial', ?, 'succeeded', 'now')",
                (job_id, f"target-{i % 2}"),
            )

    # Test filtering by state
    jobs, _ = db.job_summaries(state="running")
    assert len(jobs) == 1
    assert jobs[0]["id"] == "job_test_0"

    # Test filtering by project_id
    jobs, _ = db.job_summaries(project_id=p2.id)
    assert len(jobs) == 2
    assert {j["id"] for j in jobs} == {"job_test_3", "job_test_4"}

    # Test filtering by workflow
    jobs, _ = db.job_summaries(agent="workflow-a")
    assert len(jobs) == 3
    assert {j["id"] for j in jobs} == {"job_test_0", "job_test_2", "job_test_4"}

    # Test filtering by target
    jobs, _ = db.job_summaries(target="target-1")
    assert len(jobs) == 2
    assert {j["id"] for j in jobs} == {"job_test_1", "job_test_3"}

    # Test q filter with wildcard escaping (e.g. searching for "_test_")
    jobs, _ = db.job_summaries(q="_test_")
    assert len(jobs) == 5

    # Keyset pagination with limit=2
    # Order: created_at DESC, id DESC: jobs 4, 3, 2, 1, 0
    page1, cursor1 = db.job_summaries(limit=2)
    assert len(page1) == 2
    assert [j["id"] for j in page1] == ["job_test_4", "job_test_3"]
    assert cursor1 is not None

    page2, cursor2 = db.job_summaries(cursor=cursor1, limit=2)
    assert len(page2) == 2
    assert [j["id"] for j in page2] == ["job_test_2", "job_test_1"]
    assert cursor2 is not None

    page3, cursor3 = db.job_summaries(cursor=cursor2, limit=2)
    assert len(page3) == 1
    assert [j["id"] for j in page3] == ["job_test_0"]
    assert cursor3 is None

    # Test options: unfiltered distinct values across all jobs
    opts = db.job_filter_options()
    assert opts["states"] == ["running", "succeeded"]
    assert opts["agents"] == ["workflow-a", "workflow-b"]
    assert opts["targets"] == ["target-0", "target-1"]
    assert opts["projects"] == [{"id": "p1", "root": "/root1"}, {"id": "p2", "root": "/root2"}]

    db.close()


def test_job_summaries_reports_has_pending_question_only_for_open_questions(tmp_path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        for job_id in ("job-open", "job-answered", "job-expired", "job-none", "job-queued"):
            db.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="adviser",
                profile="balanced",
                prompt="p",
                plan_json="{}",
                session=job_id,
            )
            if job_id != "job-queued":
                db.start_job(job_id)

        open_qid = db.ask_question("job-open", "Proceed with step 2?")
        assert open_qid is not None
        answered_qid = db.ask_question("job-answered", "Use option A?")
        assert answered_qid is not None
        assert db.answer_question(answered_qid, "yes") is True
        expired_qid = db.ask_question("job-expired", "Still there?")
        assert expired_qid is not None
        assert db.expire_question(expired_qid) is True

        rows, _ = db.job_summaries()
        by_id = {row["id"]: row for row in rows}
        assert by_id["job-open"]["has_pending_question"] is True
        assert by_id["job-answered"]["has_pending_question"] is False
        assert by_id["job-expired"]["has_pending_question"] is False
        assert by_id["job-none"]["has_pending_question"] is False
        assert by_id["job-queued"]["has_pending_question"] is False
        assert all(type(row["has_pending_question"]) is bool for row in rows)

        assert db.answer_question(open_qid, "go") is True
        rows_after, _ = db.job_summaries()
        assert next(row for row in rows_after if row["id"] == "job-open")["has_pending_question"] is False
    finally:
        db.close()


def test_job_summaries_active_filter_combines_with_other_filters(tmp_path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        p1 = db.upsert_project(project_id="p1", root="/r1")
        p2 = db.upsert_project(project_id="p2", root="/r2")
        specs = [
            ("act-q-1", p1.id, "adviser", "queued", "t1"),
            ("act-r-1", p1.id, "adviser", "running", "t1"),
            ("act-r-2", p2.id, "code-review", "running", "t2"),
            ("term-ok", p1.id, "adviser", "succeeded", "t1"),
            ("term-fail", p1.id, "adviser", "failed", "t1"),
            ("term-cancel", p1.id, "adviser", "cancelled", "t1"),
            ("term-int", p1.id, "adviser", "interrupted", "t1"),
        ]
        for job_id, project_id, agent, state, target in specs:
            db.create_job(
                job_id=job_id,
                project_id=project_id,
                agent=agent,
                profile="balanced",
                prompt="p",
                plan_json="{}",
                session=job_id,
            )
            with db._connection:
                db._connection.execute("UPDATE jobs SET state=? WHERE id=?", (state, job_id))
                db._connection.execute(
                    "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) "
                    "VALUES (?, 1, 'initial', ?, ?, 'now')",
                    (job_id, target, state),
                )

        active_rows, _ = db.job_summaries(active=True)
        assert {row["id"] for row in active_rows} == {"act-q-1", "act-r-1", "act-r-2"}

        combined, _ = db.job_summaries(active=True, project_id=p1.id, agent="adviser", target="t1", q="r-1")
        assert [row["id"] for row in combined] == ["act-r-1"]

        running_only, _ = db.job_summaries(active=True, state="running")
        assert {row["id"] for row in running_only} == {"act-r-1", "act-r-2"}

        impossible, _ = db.job_summaries(active=True, state="succeeded")
        assert impossible == []

        all_rows, _ = db.job_summaries(active=False)
        assert len(all_rows) == len(specs)
    finally:
        db.close()




def _wal_copy_hook(monkeypatch, on_wal_copy):
    """Route shutil.copyfile through ``on_wal_copy`` for the -wal source only."""
    import shutil

    real_copyfile = shutil.copyfile
    wal_copies: list[str] = []

    def copyfile(source, destination, *args, **kwargs):
        if str(source).endswith("-wal"):
            wal_copies.append(str(source))
            on_wal_copy(source)
        return real_copyfile(source, destination, *args, **kwargs)

    monkeypatch.setattr(shutil, "copyfile", copyfile)
    return wal_copies


def test_probe_version_restarts_when_wal_vanishes_after_the_existence_check(tmp_path, monkeypatch) -> None:
    from pathlib import Path

    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="project", root="/project")
    wal = Path(f"{database._path}-wal")
    expected = schema._probe_version(database._path)
    assert expected
    assert wal.exists()

    def vanish(source) -> None:
        # A closing daemon checkpoints the WAL into the main file, then deletes it.
        if Path(source).exists() and len(copies) == 1:
            database._connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            # The writer closes first: Windows refuses to delete a file another handle holds open.
            database._connection.close()
            Path(source).unlink(missing_ok=True)
            raise FileNotFoundError(source)

    copies = _wal_copy_hook(monkeypatch, vanish)
    assert schema._probe_version(database._path) == expected
    assert len(copies) >= 1
    assert not list(tmp_path.glob(".version-probe-*"))


def test_probe_version_gives_up_after_three_attempts(tmp_path, monkeypatch) -> None:
    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="project", root="/project")

    def always_vanished(source) -> None:
        raise FileNotFoundError(source)

    copies = _wal_copy_hook(monkeypatch, always_vanished)
    with pytest.raises(FileNotFoundError):
        schema._probe_version(database._path)
    assert len(copies) == 3
    assert not list(tmp_path.glob(".version-probe-*"))


def test_target_with_null_backend_writes_empty_backend_attempt(tmp_path):
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    database.create_job(
        job_id="null-backend", project_id=project.id, agent="implement", profile="balanced",
        prompt="p", plan_json=json.dumps({"targets": [{"id": "t", "backend": None}]}),
        session="s",
    )
    database.finish_job("null-backend", "failed", target="t")
    row = database._connection.execute(
        "SELECT state, backend FROM attempts WHERE job_id='null-backend'",
    ).fetchone()
    assert tuple(row) == ("failed", "")
    database.close()


def test_interrupt_active_jobs_leaves_a_job_that_turned_terminal_after_the_select(tmp_path, monkeypatch):
    real_connect = sqlite3.connect
    race: dict[str, object] = {}

    class Selected:
        def __init__(self, rows):
            self._rows = rows

        def fetchall(self):
            return self._rows

    class RacingConnection(sqlite3.Connection):
        def execute(self, statement, *args, **kwargs):
            cursor = super().execute(statement, *args, **kwargs)
            if "state='running' ORDER BY" in statement and race.get("hook"):
                rows = cursor.fetchall()
                hook, race["hook"] = race["hook"], None
                hook()
                return Selected(rows)
            return cursor

    monkeypatch.setattr(sqlite3, "connect", lambda *a, **kw: real_connect(*a, factory=RacingConnection, **kw))
    database = Database(tmp_path / "refract.db")
    project = database.upsert_project(project_id="project", root="/project")
    for job_id in ("still-running", "finishes-first"):
        database.create_job(
            job_id=job_id, project_id=project.id, agent="implement", profile="balanced",
            prompt="p", plan_json="{}", session=job_id,
        )
        database.start_job(job_id)
    race["hook"] = lambda: database.finish_job(
        "finishes-first", "succeeded", text="done", target="t", model="m", tokens={"input": 5},
    )

    database.interrupt_active_jobs()

    assert database.job_record("finishes-first")["state"] == "succeeded"
    finished = database.job_record("finishes-first")
    assert (finished["state"], finished["tok_input"]) == ("succeeded", 5)
    assert database.job_record("still-running")["state"] == "interrupted"
    database.close()


def test_fresh_database_is_schema_v3_without_removed_tables(tmp_path) -> None:
    path = tmp_path / "refract.db"
    Database(path).close()

    with closing(sqlite3.connect(path)) as connection:
        assert connection.execute("PRAGMA user_version").fetchone()[0] == 3
        tables = {row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    assert not tables & {"job_metrics", "telemetry_outbox", "sessions", "target_sessions"}
