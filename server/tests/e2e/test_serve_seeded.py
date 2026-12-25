"""The e2e seed: its rows, its files, and its equivalence to the seed that the Python store wrote."""

from __future__ import annotations

import ast
import re
import sqlite3
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import pytest

from tests.e2e import serve_seeded
from tests.e2e.serve_seeded import (
    PLAN,
    REPOSITORY_ROOT,
    SEEDED_BOARD_JOB_ID,
    SEEDED_BOARD_SLUG,
    SEEDED_HOST_JOB_ID,
    SEEDED_STEPS,
    SEEDED_STEPS_JOB_ID,
    SEEDED_WORKER_SESSION_ID,
    TOKENS,
    seed,
)

SCHEMA12 = Path(__file__).with_name("schema12.sql")


def _counts_by_reason(connection: sqlite3.Connection, since: str) -> dict[str, int]:
    """Attempts of daemon jobs started at or after since, counted by reason, as the Insights query counts them."""
    rows = connection.execute(
        "SELECT a.reason, COUNT(*) FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id"
        " WHERE a.started_at >= ? AND COALESCE(j.owner, 'daemon') != 'host' GROUP BY a.reason ORDER BY a.reason",
        (since,),
    ).fetchall()
    return {row[0]: row[1] for row in rows}


def _latest_steps(connection: sqlite3.Connection, job_id: str) -> Any:
    import json

    row = connection.execute(
        "SELECT steps FROM attempts WHERE job_id = ? ORDER BY seq DESC LIMIT 1", (job_id,)
    ).fetchone()
    return None if row is None or row[0] is None else json.loads(row[0])


def test_old_seed_attempt_counts_only_in_the_30_day_window(tmp_path: Path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    connection.row_factory = sqlite3.Row
    now = datetime.now(UTC)
    in_7_days = _counts_by_reason(connection, (now - timedelta(days=7)).isoformat())
    in_30_days = _counts_by_reason(connection, (now - timedelta(days=30)).isoformat())
    # 101 seeded jobs and the seeded board worker job; the host job is not counted.
    assert in_7_days == {"initial": 102}
    assert in_30_days == {"initial": 103}
    session = connection.execute(
        "SELECT backend_session_id FROM attempts WHERE job_id = ?", (SEEDED_BOARD_JOB_ID,)
    ).fetchone()[0]
    assert session == SEEDED_WORKER_SESSION_ID


def test_seed_writes_steps_for_one_e2e_job_only(tmp_path: Path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    assert _latest_steps(connection, SEEDED_STEPS_JOB_ID) == SEEDED_STEPS
    assert _latest_steps(connection, "e2e-seed-042") is None
    assert SEEDED_STEPS_JOB_ID == "e2e-seed-098"


def test_serve_seeded_imports_no_refract_module() -> None:
    """The seed must run against any server under test, so serve_seeded.py reads no refract code."""
    tree = ast.parse(Path(serve_seeded.__file__).read_text(encoding="utf-8"))
    imported = [
        node
        for node in ast.walk(tree)
        if (isinstance(node, ast.Import) and any(alias.name.split(".")[0] == "refract" for alias in node.names))
        or (isinstance(node, ast.ImportFrom) and (node.module or "").split(".")[0] == "refract")
    ]
    assert imported == []


@pytest.mark.python_only
def test_schema12_sql_equals_the_ddl_of_a_fresh_python_database(tmp_path: Path) -> None:
    from refract.store.database import Database

    Database(tmp_path / "fresh.db").close()
    fresh = sqlite3.connect(tmp_path / "fresh.db")
    from_sql = sqlite3.connect(tmp_path / "from-sql.db")
    from_sql.executescript(SCHEMA12.read_text(encoding="utf-8"))
    query = "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY type, name"
    assert from_sql.execute(query).fetchall() == fresh.execute(query).fetchall()
    assert from_sql.execute("PRAGMA user_version").fetchone() == fresh.execute("PRAGMA user_version").fetchone()


@pytest.mark.python_only
def test_seed_database_opens_in_the_python_store_and_reads_back(tmp_path: Path) -> None:
    from refract.store.database import Database

    seed(tmp_path)
    database = Database(tmp_path / "refract.db")
    try:
        assert database.job_steps(SEEDED_STEPS_JOB_ID) == SEEDED_STEPS
        assert database.job_steps("e2e-seed-042") is None
        project = database.project("e2e-board-project")
        assert project is not None
        board = database.board(project.id, SEEDED_BOARD_SLUG)
        assert board is not None and board.revision == 4 and board.claims == {1: ("src/app.py",), 2: ("NOTES.md",)}
        assert [item.label for item in database.checkpoints(board.id)] == ["base", "accepted"]
    finally:
        database.close()


_TIMESTAMP_COLUMNS = re.compile(r".*_at$")
_TIMESTAMP_AGES = ("<timestamp:old>", "<timestamp>")


def _snapshot(home: Path) -> dict[str, Any]:
    """Every row and file of a seeded home, with timestamps, UUIDs, and the home path replaced by placeholders."""
    connection = sqlite3.connect(home / "refract.db")
    connection.row_factory = sqlite3.Row
    placeholders: dict[str, str] = {}
    for table in ("boards", "checkpoints"):
        for index, row in enumerate(connection.execute(f"SELECT id FROM {table} ORDER BY rowid")):
            placeholders[row["id"]] = f"<{table}-{index}>"
    home_forms = (str(home), home.as_posix())

    def normalize(column: str, value: Any) -> Any:
        if not isinstance(value, str):
            return value
        if _TIMESTAMP_COLUMNS.fullmatch(column):
            # A timestamp more than a day old is the one the seed moves back in time.
            return _TIMESTAMP_AGES[datetime.fromisoformat(value) > datetime.now(UTC) - timedelta(days=1)]
        if value in placeholders:
            return placeholders[value]
        for form in home_forms:
            value = value.replace(form, "<home>")
        return value

    tables = [
        row[0]
        for row in connection.execute("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        if not row[0].startswith("sqlite_")
    ]
    rows = {
        table: [
            {column: normalize(column, row[column]) for column in row.keys()}  # noqa: SIM118 (sqlite3.Row iterates values)
            for row in connection.execute(f"SELECT * FROM {table} ORDER BY rowid")
        ]
        for table in tables
    }
    files: dict[str, bytes] = {}
    for directory in ("streams", "results"):
        for path in sorted((home / directory).glob("*")):
            files[f"{directory}/{path.name}"] = path.read_bytes()
    for path in sorted((home / "checkpoints").rglob("*")):
        relative = path.relative_to(home / "checkpoints")
        if path.is_file() and "objects" in relative.parts and not any(part.startswith(".") for part in relative.parts):
            files[f"checkpoints/{relative.as_posix()}"] = path.read_bytes()
    return {"user_version": connection.execute("PRAGMA user_version").fetchone()[0], "rows": rows, "files": files}


@pytest.mark.python_only
def test_seed_equals_the_seed_that_the_python_store_wrote(tmp_path: Path) -> None:
    python_home, sqlite_home = tmp_path / "python-store", tmp_path / "sqlite3"
    python_home.mkdir()
    sqlite_home.mkdir()
    _python_store_seed(python_home)
    seed(sqlite_home)
    expected, actual = _snapshot(python_home), _snapshot(sqlite_home)
    assert actual["user_version"] == expected["user_version"] == 12
    assert actual["files"].keys() == expected["files"].keys()
    assert actual["files"] == expected["files"]
    for table, expected_rows in expected["rows"].items():
        assert actual["rows"][table] == expected_rows, table
    assert actual["rows"].keys() == expected["rows"].keys()


def _python_store_seed(home: Path) -> None:
    """The seed as the Python store wrote it before the seed used sqlite3: the reference for the equivalence test."""
    from refract.store.database import Database

    database = Database(home / "refract.db")
    try:
        project = database.upsert_project(
            project_id="e2e-project", root=str(REPOSITORY_ROOT)
        )
        # Profile `seed` keeps these jobs apart from jobs that other e2e tests finish during the run.
        for number in range(101):
            job_id = f"e2e-seed-{number:03d}"
            database.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="advise",
                profile="seed",
                prompt=f"Seeded dashboard job {number}",
                plan_json=PLAN,
                session=f"e2e-seed-{number}",
            )
            database.start_job(job_id)
            if job_id == SEEDED_STEPS_JOB_ID:
                attempt_id = database.begin_attempt(job_id, "e2e", "initial")
                assert attempt_id is not None
                database.update_attempt_steps(attempt_id, SEEDED_STEPS)
            database.append_stream(
                job_id,
                [
                    {
                        "seq": 1,
                        "kind": "assistant.text.delta",
                        "data": {"text": f"Seeded output {number}"},
                    }
                ],
            )
            database.finish_job(
                job_id,
                "succeeded",
                text=f"Seeded result {number}",
                target="e2e",
                model="e2e",
                duration_ms=1000,
                tokens=TOKENS,
            )
        # Outside the 7 day window and inside the 30 day window, so the window switch changes the count.
        old = "e2e-metric-old"
        database.create_job(
            job_id=old,
            project_id=project.id,
            agent="advise",
            profile="seed",
            prompt="Seeded old job",
            plan_json=PLAN,
            session=old,
        )
        database.start_job(old)
        database.finish_job(
            old, "succeeded", text="Seeded old result", target="e2e", model="e2e", duration_ms=1000, tokens=TOKENS
        )
        finished = (datetime.now(UTC) - timedelta(days=20)).isoformat()
        with database._connection:
            database._connection.execute(
                "UPDATE jobs SET finished_at=?, updated_at=? WHERE id=?", (finished, finished, old)
            )
            database._connection.execute(
                "UPDATE attempts SET started_at=?, finished_at=? WHERE job_id=?", (finished, finished, old)
            )
        _python_store_seed_board(database, home)
    finally:
        database.close()


def _python_store_seed_board(database: Any, home: Path) -> None:
    from refract.checkpoints import CheckpointPolicy, capture

    root = home / "board-project"
    (root / "src").mkdir(parents=True)
    (root / "src" / "app.py").write_text("print('one')\n", encoding="utf-8")
    project = database.upsert_project(project_id="e2e-board-project", root=str(root))
    store = home / "checkpoints" / project.id
    policy = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=())
    board = database.create_board(
        project.id,
        SEEDED_BOARD_SLUG,
        [
            {"number": 1, "title": "Change the app", "files": ["src/app.py"]},
            {"number": 2, "title": "Write the notes", "files": ["NOTES.md"], "depends_on": [1]},
        ],
    )
    base = capture(root, store, policy)
    database.add_checkpoint(
        board.id, phase=None, label="base", manifest_sha=base.manifest_sha, files=base.files, bytes_=base.bytes
    )
    (root / "src" / "app.py").write_text("print('two')\n", encoding="utf-8")
    (root / "NOTES.md").write_text("# Notes\n", encoding="utf-8")
    worker = capture(root, store, policy)
    database.add_checkpoint(
        board.id, phase=1, label="accepted", manifest_sha=worker.manifest_sha, files=worker.files, bytes_=worker.bytes
    )
    board = database.set_claims(board.id, board.revision, {1: ["src/app.py"], 2: ["NOTES.md"]}, casefold=False)
    board = database.update_phase(
        board.id, board.revision, 1, {"status": "done", "summary": "The app prints two.", "spec_status": "PASS"}
    )
    database.write_board_state(board.id, board.revision, state={"next_action": "Review phase 1"})
    database.add_post(
        board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt",
        body="Change **app.py** to print two.", mentions=[],
    )
    # A daemon worker job of phase 1 whose attempt recorded a worker CLI session.
    database.create_job(
        job_id=SEEDED_BOARD_JOB_ID, project_id=project.id, agent="worker", profile="seed",
        prompt="Seeded board worker job", plan_json=PLAN, session=SEEDED_BOARD_JOB_ID, board_id=board.id, phase=1,
    )
    database.start_job(SEEDED_BOARD_JOB_ID)
    attempt_id = database.begin_attempt(SEEDED_BOARD_JOB_ID, "e2e", "initial", backend_session_id=SEEDED_WORKER_SESSION_ID)
    assert attempt_id is not None
    database.finish_job(
        SEEDED_BOARD_JOB_ID, "succeeded", text="Seeded board worker result", target="e2e", model="e2e",
        duration_ms=1000, tokens=TOKENS,
    )
    database.add_post(
        board.id, phase=1, author_kind="job", author_job_id=SEEDED_BOARD_JOB_ID, kind="note",
        body="Done. The patch touches `src/app.py` only.", mentions=["role:coordinator"],
    )
    # A host job of phase 1: its `result` post comes from the server when the job succeeds.
    database.open_host_job(
        job_id=SEEDED_HOST_JOB_ID, project_id=project.id, agent="worker", session=SEEDED_HOST_JOB_ID,
        prompt="Seeded host job", plan_json=PLAN, board_id=board.id, phase=1, model="sonnet",
    )
    database.finish_host_job(SEEDED_HOST_JOB_ID, "succeeded", text="Phase 1 is implemented.")
