"""Schema v12 DDL, state CHECKs, in-place v1-v11 migrations, and `.bak` retire for other versions."""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import shutil
import sqlite3
import threading
from contextlib import closing
from pathlib import Path
from typing import get_args

import pytest

from refract.models import FAILURE_KINDS, JobState
from refract.store import schema
from refract.store.pool import Pool

V3_TABLES = {
    "projects", "jobs", "attempts", "questions", "session_routes", "backend_sessions",
    "target_health",
}
BOARD_TABLES = {
    "boards", "phases", "posts", "mentions", "board_reads", "claims", "checkpoints", "board_debt",
    "workspaces", "pulls",
}
V8_BOARD_TABLES = BOARD_TABLES - {"board_debt", "workspaces", "pulls"}
CURRENT_TABLES = V3_TABLES | BOARD_TABLES
_V2_CARD_STATES = ("todo", "in_progress", "in_review", "done", "cancelled")
# Frozen: schema versions 1 to 4 accept these reasons only; `resume` arrived with schema 5.
_V4_ATTEMPT_REASONS = ("initial", "retry", "fresh_session", "fallback")


def open_pool(tmp_path: Path, name: str = "refract.db") -> Pool:
    path = tmp_path / name
    schema.initialize(path)
    return Pool(path)


# Attempt columns that migrations after schema 6 add; rows read from an older backup lack them.
_ADDED_ATTEMPT_COLUMNS = ("new_session", "backend_session_id")


def tables(connection: sqlite3.Connection) -> set[str]:
    rows = connection.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
    return {row[0] for row in rows}


def make_legacy(path: Path, version: int, *, wal: bool) -> None:
    """Write a database at user_version `version`; with `wal`, keep its -wal and -shm beside it."""
    scratch = path.parent / f".scratch-{version}"
    scratch.mkdir()
    with closing(sqlite3.connect(scratch / "legacy.db")) as connection:
        connection.execute("PRAGMA journal_mode=WAL")
        connection.execute(f"PRAGMA user_version={version}")
        connection.execute("CREATE TABLE legacy (id INTEGER PRIMARY KEY, note TEXT)")
        connection.execute("INSERT INTO legacy(note) VALUES ('kept')")
        connection.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"legacy.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(scratch / "legacy.db")) as connection:
            connection.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(scratch / "legacy.db", path)
    shutil.rmtree(scratch)


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_fresh_database_is_schema_v12_with_foreign_keys(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        assert connection.execute("PRAGMA user_version").fetchone()[0] == 12
        assert connection.execute("PRAGMA foreign_keys").fetchone()[0] == 1
        assert tables(connection) == CURRENT_TABLES
        job_columns = {
            row["name"]: row for row in connection.execute("PRAGMA table_info(jobs)")
        }
        assert "dismissed" in job_columns
        assert job_columns["dismissed"]["type"] == "INTEGER"
        assert job_columns["dismissed"]["notnull"] == 1
        assert job_columns["dismissed"]["dflt_value"] == "0"
        assert "workspace_root" in job_columns
        assert job_columns["workspace_root"]["type"] == "TEXT"
        assert job_columns["workspace_root"]["notnull"] == 0
        assert job_columns["workspace_root"]["dflt_value"] is None
        assert job_columns["session_key"]["type"] == "TEXT"
        assert job_columns["session_key"]["notnull"] == 0
        assert job_columns["session_key"]["dflt_value"] is None
        checkpoint_columns = {
            row["name"]: row for row in connection.execute("PRAGMA table_info(checkpoints)")
        }
        assert "source" in checkpoint_columns
        assert checkpoint_columns["source"]["type"] == "TEXT"
        assert checkpoint_columns["source"]["notnull"] == 1
        assert checkpoint_columns["source"]["dflt_value"] == "'checkout'"
        assert list(checkpoint_columns)[-1] == "paths"
        assert checkpoint_columns["paths"]["type"] == "TEXT"
        assert checkpoint_columns["paths"]["notnull"] == 0
        assert checkpoint_columns["paths"]["dflt_value"] is None
        assert list(connection.execute("PRAGMA table_info(workspaces)"))
        assert [row["name"] for row in connection.execute("PRAGMA table_info(workspaces)")] == [
            "id", "board_id", "phase", "root", "base_checkpoint", "state", "created_at", "updated_at",
        ]
        assert [row["name"] for row in connection.execute("PRAGMA table_info(pulls)")] == [
            "board_id", "consumer_phase", "producer_phase", "checkpoint_id", "created_at",
        ]
        attempt_columns = {
            row["name"]: row for row in connection.execute("PRAGMA table_info(attempts)")
        }
        assert "steps" in attempt_columns
        assert attempt_columns["steps"]["type"] == "TEXT"
        assert attempt_columns["steps"]["notnull"] == 0
        assert attempt_columns["steps"]["dflt_value"] is None
        assert "reasoning" in attempt_columns
        assert attempt_columns["reasoning"]["type"] == "TEXT"
        assert attempt_columns["reasoning"]["notnull"] == 1
        assert attempt_columns["reasoning"]["dflt_value"] == "''"
        assert list(attempt_columns)[-2:] == ["new_session", "backend_session_id"]
        assert attempt_columns["new_session"]["type"] == "INTEGER"
        assert attempt_columns["new_session"]["notnull"] == 0
        assert attempt_columns["new_session"]["dflt_value"] is None
        assert attempt_columns["backend_session_id"]["type"] == "TEXT"
        assert attempt_columns["backend_session_id"]["notnull"] == 0
        assert attempt_columns["backend_session_id"]["dflt_value"] is None
    finally:
        pool.close()


def test_reopening_a_v9_database_keeps_it(tmp_path):
    pool = open_pool(tmp_path)
    pool.connection.execute("INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')")
    pool.connection.commit()
    pool.close()
    pool = open_pool(tmp_path)
    try:
        assert pool.connection.execute("SELECT root FROM projects").fetchone()[0] == "/p"
        assert [p.name for p in tmp_path.iterdir() if ".bak" in p.name] == []
    finally:
        pool.close()


def seed_job(connection: sqlite3.Connection, job_id: str = "j", state: str = "queued") -> None:
    connection.execute("INSERT OR IGNORE INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')")
    connection.execute(
        "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
        "VALUES (?, 'p', 'advise', 'x', 's', 'hi', ?, '{}', 'now', 'now')",
        (job_id, state),
    )


@pytest.mark.parametrize(
    ("sql", "params"),
    [
        (
            (
                "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
                "VALUES ('b', 'p', 'w', 'x', 's', 'hi', 'bogus', '{}', 'now', 'now')"
            ),
            (),
        ),
        ("INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'bogus', 't', 'running', 'now')", ()),
        ("INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'initial', 't', 'bogus', 'now')", ()),
        (
            (
                "INSERT INTO attempts(job_id, seq, reason, target, state, replay_safe, started_at) "
                "VALUES ('j', 1, 'initial', 't', 'running', 2, 'now')"
            ),
            (),
        ),
        ("INSERT INTO questions(job_id, text, state, asked_at) VALUES ('j', 'q', 'bogus', 'now')", ()),
        ("INSERT INTO target_health(target_id, consecutive_failures) VALUES ('t', -1)", ()),
        ("INSERT INTO target_health(target_id, cooldown_s) VALUES ('t', -1)", ()),
        ("UPDATE jobs SET failure_kind='bogus' WHERE id='j'", ()),
        ("UPDATE jobs SET dismissed=2 WHERE id='j'", ()),
        ("UPDATE jobs SET dismissed=-1 WHERE id='j'", ()),
    ],
)
def test_check_constraints_reject_unknown_values(tmp_path, sql, params):
    pool = open_pool(tmp_path)
    try:
        seed_job(pool.connection)
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            pool.connection.execute(sql, params)
    finally:
        pool.close()


def test_attempts_and_questions_cascade_with_the_job_and_seq_is_unique(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        seed_job(connection)
        connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'initial', 't', 'running', 'now')"
        )
        with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
            connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'retry', 't', 'running', 'now')"
            )
        connection.execute("INSERT INTO questions(job_id, text, state, asked_at) VALUES ('j', 'q', 'open', 'now')")
        connection.execute("DELETE FROM jobs WHERE id='j'")
        assert connection.execute("SELECT COUNT(*) FROM attempts").fetchone()[0] == 0
        assert connection.execute("SELECT COUNT(*) FROM questions").fetchone()[0] == 0
    finally:
        pool.close()


@pytest.mark.parametrize("version", [21, 13, 0])
def test_other_user_version_is_renamed_with_wal_and_shm(tmp_path, version, caplog):
    path = tmp_path / "refract.db"
    make_legacy(path, version, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}
    with caplog.at_level(logging.WARNING):
        pool = open_pool(tmp_path)
    try:
        backup = tmp_path / f"refract.db.{version}.bak"
        for suffix in ("", "-wal", "-shm"):
            assert digest(Path(f"{backup}{suffix}")) == before[suffix]
        assert pool.connection.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert tables(pool.connection) == CURRENT_TABLES
    finally:
        pool.close()
    warnings = [r for r in caplog.records if r.levelno == logging.WARNING and str(backup) in r.getMessage()]
    assert len(warnings) == 1
    assert [r for r in caplog.records if r.levelno >= logging.WARNING] == warnings
    with closing(sqlite3.connect(backup)) as legacy:
        assert legacy.execute("SELECT note FROM legacy").fetchone()[0] == "kept"


def test_missing_wal_and_shm_are_fine(tmp_path):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=False)
    assert not Path(f"{path}-wal").exists()
    pool = open_pool(tmp_path)
    try:
        assert (tmp_path / "refract.db.21.bak").exists()
        assert sorted(p.name for p in tmp_path.iterdir() if p.name.startswith("refract.db.21.bak")) == [
            "refract.db.21.bak", "refract.db.21.bak-shm", "refract.db.21.bak-wal",
        ]
        assert pool.connection.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
    finally:
        pool.close()


def test_existing_backup_is_never_overwritten(tmp_path):
    path = tmp_path / "refract.db"
    first = tmp_path / "refract.db.21.bak"
    first.write_bytes(b"older backup")
    make_legacy(path, 21, wal=False)
    pool = open_pool(tmp_path)
    try:
        assert first.read_bytes() == b"older backup"
        extra = [p for p in tmp_path.iterdir() if p.name.startswith("refract.db.21.bak") and p != first]
        assert sorted(p.name for p in extra) == ["refract.db.21.bak.1", "refract.db.21.bak.1-shm", "refract.db.21.bak.1-wal"]
        with closing(sqlite3.connect(tmp_path / "refract.db.21.bak.1")) as legacy:
            assert legacy.execute("SELECT note FROM legacy").fetchone()[0] == "kept"
    finally:
        pool.close()


def test_empty_database_file_is_used_without_a_backup(tmp_path):
    (tmp_path / "refract.db").touch()
    pool = open_pool(tmp_path)
    try:
        assert pool.connection.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert not [p for p in tmp_path.iterdir() if ".bak" in p.name]
    finally:
        pool.close()


def test_failed_schema_creation_leaves_no_half_built_database(tmp_path, monkeypatch):
    monkeypatch.setattr(schema, "DDL", schema.DDL.replace("PRAGMA user_version", "CREATE TABLE broken (;\nPRAGMA user_version"))
    with pytest.raises(sqlite3.Error):
        schema.initialize(tmp_path / "refract.db")
    with closing(sqlite3.connect(tmp_path / "refract.db")) as connection:
        assert connection.execute("PRAGMA user_version").fetchone()[0] == 0
        assert tables(connection) == set()


def test_pool_runs_each_transaction_on_one_of_a_fixed_set_of_threads(tmp_path):
    pool = open_pool(tmp_path)
    pool.close()
    pool = Pool(tmp_path / "refract.db", size=3)
    seen: list[set[int]] = []
    lock = threading.Lock()
    barrier = threading.Barrier(3)

    def transaction(connection: sqlite3.Connection, index: int) -> int:
        if index < 3:
            barrier.wait(timeout=5)
        idents = {threading.get_ident()}
        with pool.transaction() as tx:
            assert tx is connection
            tx.execute("INSERT INTO projects(id, root, created_at) VALUES (?, ?, 'now')", (str(index), f"/{index}"))
            idents.add(threading.get_ident())
        with lock:
            seen.append(idents)
        return threading.get_ident()

    try:
        futures = [pool.submit(transaction, index) for index in range(12)]
        workers = {future.result(timeout=10) for future in futures}
        assert all(len(idents) == 1 for idents in seen)
        assert len(workers) == 3
        assert pool.run(lambda c: c.execute("SELECT COUNT(*) FROM projects").fetchone()[0]) == 12
    finally:
        pool.close()


def test_transaction_rolls_back_on_error_and_close_closes_every_connection(tmp_path):
    pool = open_pool(tmp_path)
    with pytest.raises(RuntimeError), pool.transaction() as tx:
        tx.execute("INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')")
        raise RuntimeError("boom")
    assert pool.connection.execute("SELECT COUNT(*) FROM projects").fetchone()[0] == 0
    worker_connection = pool.run(lambda c: c)
    main_connection = pool.connection
    assert worker_connection is not main_connection
    pool.close()
    for connection in (worker_connection, main_connection):
        with pytest.raises(sqlite3.ProgrammingError, match="closed"):
            connection.execute("SELECT 1")
    with pytest.raises(sqlite3.ProgrammingError, match="closed"):
        _ = pool.connection


def test_retire_leaves_a_dangling_symlink_backup_intact_and_uses_the_next_name(tmp_path):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=False)
    dangling = tmp_path / "refract.db.21.bak"
    try:
        dangling.symlink_to(tmp_path / "missing-target")
    except (OSError, NotImplementedError):
        pytest.skip("symlinks unavailable")
    schema.initialize(path)
    assert dangling.is_symlink() and not dangling.exists()
    with closing(sqlite3.connect(tmp_path / "refract.db.21.bak.1")) as backup:
        assert backup.execute("SELECT note FROM legacy").fetchone()[0] == "kept"
    with closing(sqlite3.connect(path)) as fresh:
        assert fresh.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION


def test_retire_retries_the_whole_set_and_removes_partial_copies_when_a_name_is_taken_mid_set(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=True)
    original = schema.shutil.copyfileobj
    raced = []

    def copyfileobj(src, dst, *args, **kwargs):
        if not raced and dst.name == f"{path}.21.bak-wal":
            raced.append(dst.name)
            Path(f"{path}.21.bak-shm").write_bytes(b"racing backup")
        return original(src, dst, *args, **kwargs)

    monkeypatch.setattr(schema.shutil, "copyfileobj", copyfileobj)
    schema.initialize(path)
    assert raced
    assert (tmp_path / "refract.db.21.bak-shm").read_bytes() == b"racing backup"
    assert not (tmp_path / "refract.db.21.bak").exists() and not (tmp_path / "refract.db.21.bak-wal").exists()
    assert (tmp_path / "refract.db.21.bak.1-wal").exists()
    with closing(sqlite3.connect(tmp_path / "refract.db.21.bak.1")) as backup:
        assert backup.execute("SELECT note FROM legacy").fetchone()[0] == "kept"


def test_retire_copy_error_leaves_originals_identical_and_reraises(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=True)
    before = {suffix: Path(f"{path}{suffix}").read_bytes() for suffix in ("", "-wal", "-shm")}
    original = schema.shutil.copyfileobj

    def copyfileobj(src, dst, *args, **kwargs):
        if dst.name.endswith("-shm"):
            raise OSError("disk full")
        return original(src, dst, *args, **kwargs)

    monkeypatch.setattr(schema.shutil, "copyfileobj", copyfileobj)
    with pytest.raises(OSError, match="disk full"):
        schema.initialize(path)
    for suffix, data in before.items():
        assert Path(f"{path}{suffix}").read_bytes() == data
    assert not [p for p in tmp_path.iterdir() if ".bak" in p.name]


def test_retire_main_unlink_failure_leaves_a_complete_backup_set(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=True)
    before = {suffix: Path(f"{path}{suffix}").read_bytes() for suffix in ("", "-wal", "-shm")}
    original = schema.os.unlink

    def unlink(name, *args, **kwargs):
        if str(name) == str(path):
            raise PermissionError("locked")
        return original(name, *args, **kwargs)

    monkeypatch.setattr(schema.os, "unlink", unlink)
    with pytest.raises(PermissionError):
        schema.initialize(path)
    backup = f"{path}.21.bak"
    for suffix, data in before.items():
        assert Path(f"{backup}{suffix}").read_bytes() == data
    assert path.read_bytes() == before[""]
    assert not Path(f"{path}-wal").exists() and not Path(f"{path}-shm").exists()


def test_retire_without_sidecars_makes_empty_placeholders_and_a_usable_backup(tmp_path):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=False)
    schema.initialize(path)
    backup = tmp_path / "refract.db.21.bak"
    assert Path(f"{backup}-wal").read_bytes() == b"" and Path(f"{backup}-shm").read_bytes() == b""
    with closing(sqlite3.connect(backup)) as legacy:
        assert legacy.execute("PRAGMA user_version").fetchone()[0] == 21
        assert legacy.execute("SELECT note FROM legacy").fetchone()[0] == "kept"


def test_retire_does_not_pair_the_backup_with_an_unrelated_existing_wal(tmp_path):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=False)
    stray = tmp_path / "refract.db.21.bak-wal"
    stray.write_bytes(b"unrelated wal")
    schema.initialize(path)
    assert stray.read_bytes() == b"unrelated wal"
    assert not (tmp_path / "refract.db.21.bak").exists() and not (tmp_path / "refract.db.21.bak-shm").exists()
    with closing(sqlite3.connect(tmp_path / "refract.db.21.bak.1")) as backup:
        assert backup.execute("SELECT note FROM legacy").fetchone()[0] == "kept"


@pytest.mark.skipif(os.name == "nt", reason="directories cannot be opened for fsync on Windows")
def test_retire_fsyncs_the_directory_after_the_backups_and_before_any_unlink(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    make_legacy(path, 21, wal=True)
    events: list[str] = []
    directory = os.stat(tmp_path)
    original_fsync, original_unlink = os.fsync, os.unlink

    def fsync(fd):
        stat = os.fstat(fd)
        if (stat.st_dev, stat.st_ino) == (directory.st_dev, directory.st_ino):
            events.append("fsync-dir")
        return original_fsync(fd)

    def unlink(name, *args, **kwargs):
        if str(name).startswith(str(path)) and ".bak" not in str(name):
            events.append("unlink-original")
        return original_unlink(name, *args, **kwargs)

    monkeypatch.setattr(schema.os, "fsync", fsync)
    monkeypatch.setattr(schema.os, "unlink", unlink)
    schema.initialize(path)
    assert events.index("fsync-dir") < events.index("unlink-original")
    assert events.count("fsync-dir") >= 1
    assert len(Path(f"{path}.21.bak").read_bytes()) > 0


def _in_sql(values: tuple[str, ...]) -> str:
    return ", ".join(f"'{value}'" for value in values)


def _legacy_ddl(version: int) -> str:
    """Authentic DDL for historical schema v1 (workflow column) or v2 (agent column)."""
    col = "workflow" if version == 1 else "agent"
    states = _in_sql(get_args(JobState))
    failure_kinds = _in_sql(FAILURE_KINDS)
    attempt_reasons = _in_sql(_V4_ATTEMPT_REASONS)
    question_states = _in_sql(schema.QUESTION_STATES)
    card_states = _in_sql(_V2_CARD_STATES)
    return f"""
    CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    );
    CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        {col} TEXT NOT NULL,
        profile TEXT NOT NULL,
        target_pin TEXT NOT NULL DEFAULT '',
        session TEXT NOT NULL,
        fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
        from_job TEXT NOT NULL DEFAULT '',
        prompt TEXT,
        state TEXT NOT NULL CHECK (state IN ({states})),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({failure_kinds})),
        error TEXT NOT NULL DEFAULT '',
        next_target TEXT NOT NULL DEFAULT '',
        result TEXT,
        events_committed INTEGER NOT NULL DEFAULT 0 CHECK (events_committed >= 0),
        content_pruned INTEGER NOT NULL DEFAULT 0 CHECK (content_pruned IN (0, 1)),
        pgid INTEGER,
        plan_json TEXT NOT NULL,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ({attempt_reasons})),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ({states})),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({failure_kinds})),
        replay_safe INTEGER NOT NULL DEFAULT 0 CHECK (replay_safe IN (0, 1)),
        started_at TEXT NOT NULL,
        finished_at TEXT,
        duration_ms INTEGER,
        tok_context_used INTEGER,
        tok_context_window INTEGER,
        tok_input INTEGER,
        tok_output INTEGER,
        tok_cache_read INTEGER,
        tok_cache_write INTEGER,
        UNIQUE (job_id, seq)
    );
    CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ({question_states})),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    );
    CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        {col} TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, {col})
    );
    CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        {col} TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, {col}, target_key)
    );
    CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE cards (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        state TEXT NOT NULL CHECK (state IN ({card_states})),
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE card_jobs (
        card_id TEXT NOT NULL REFERENCES cards(id),
        job_id TEXT NOT NULL,
        linked_at TEXT NOT NULL,
        PRIMARY KEY (card_id, job_id)
    );
    CREATE TABLE card_moves (
        id INTEGER PRIMARY KEY,
        card_id TEXT NOT NULL REFERENCES cards(id),
        from_state TEXT CHECK (from_state IS NULL OR from_state IN ({card_states})),
        to_state TEXT NOT NULL CHECK (to_state IN ({card_states})),
        note TEXT NOT NULL DEFAULT '',
        at TEXT NOT NULL
    );
    CREATE INDEX jobs_state_idx ON jobs(state, created_at);
    CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
    CREATE INDEX attempts_job_idx ON attempts(job_id, seq);
    CREATE INDEX questions_job_idx ON questions(job_id, state);
    CREATE INDEX cards_project_idx ON cards(project_id, updated_at);
    CREATE INDEX card_moves_card_idx ON card_moves(card_id, id);
    CREATE INDEX card_jobs_job_idx ON card_jobs(job_id);
    PRAGMA user_version={version};
    """


def _seed_legacy_rows(conn: sqlite3.Connection, *, version: int) -> None:
    col = "workflow" if version == 1 else "agent"
    roles = ("implement", "review", "consult", "other") if version == 1 else (
        "worker", "review", "advise", "general",
    )
    conn.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
    for idx, role in enumerate(roles, start=1):
        plan_key = "workflow" if version == 1 else "agent"
        plan = json.dumps({"profile": "default", plan_key: role, "selection": {"targets": ["t1"]}, "targets": []})
        conn.execute(
            f"INSERT INTO jobs(id, project_id, {col}, profile, session, prompt, state, plan_json, created_at, updated_at) "
            "VALUES (?, 'p1', ?, 'default', 's1', 'do work', 'succeeded', ?, 'now', 'now')",
            (f"j{idx}", role, plan),
        )
        conn.execute(
            f"INSERT INTO session_routes(project_id, session, {col}, sticky_target, updated_at) "
            "VALUES ('p1', 's1', ?, 't1', 'now')",
            (role,),
        )
        conn.execute(
            f"INSERT INTO backend_sessions(project_id, session, {col}, target_key, backend_session_id, updated_at) "
            "VALUES ('p1', 's1', ?, 't1', ?, 'now')",
            (role, f"bs-{role}"),
        )
    conn.execute(
        "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, duration_ms, tok_input) "
        "VALUES (10, 'j1', 1, 'initial', 't1', 'claude', 'm1', 'succeeded', 'now', 120, 42)"
    )
    conn.execute(
        "INSERT INTO questions(id, job_id, attempt_id, text, state, answer, asked_at, answered_at) "
        "VALUES (20, 'j1', 10, 'proceed?', 'answered', 'yes', 'now', 'later')"
    )
    conn.execute(
        "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, last_success_at, cooldown_s, probe_job_id) "
        "VALUES ('t1', 2, '2030-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 60, 'j1')"
    )
    conn.execute(
        "INSERT INTO cards(id, project_id, title, body, state, created_at, updated_at) "
        "VALUES ('c1', 'p1', 'Card title', 'Card body', 'todo', 'now', 'now')"
    )
    conn.execute("INSERT INTO card_jobs(card_id, job_id, linked_at) VALUES ('c1', 'j1', 'now')")
    conn.execute(
        "INSERT INTO card_moves(id, card_id, from_state, to_state, note, at) VALUES (1, 'c1', NULL, 'todo', '', 'now')"
    )


def _make_legacy_schema_db(path: Path, version: int, *, wal: bool) -> None:
    """Create a populated v1 or v2 database with optional WAL sidecars."""
    scratch = path.parent / f".scratch-v{version}"
    scratch.mkdir()
    db_file = scratch / "refract.db"
    with closing(sqlite3.connect(db_file)) as conn:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(_legacy_ddl(version))
        _seed_legacy_rows(conn, version=version)
        conn.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"refract.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(db_file)) as conn:
            conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(db_file, path)
    shutil.rmtree(scratch)


def _make_v1_db(path: Path, *, wal: bool) -> None:
    _make_legacy_schema_db(path, 1, wal=wal)


def _make_v2_db(path: Path, *, wal: bool) -> None:
    _make_legacy_schema_db(path, 2, wal=wal)


def _v3_ddl() -> str:
    """Authentic DDL for historical schema v3 (attempts.steps without attempts.reasoning)."""
    states = _in_sql(get_args(JobState))
    failure_kinds = _in_sql(FAILURE_KINDS)
    attempt_reasons = _in_sql(_V4_ATTEMPT_REASONS)
    question_states = _in_sql(schema.QUESTION_STATES)
    return f"""
    CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    );
    CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        agent TEXT NOT NULL,
        profile TEXT NOT NULL,
        target_pin TEXT NOT NULL DEFAULT '',
        session TEXT NOT NULL,
        fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
        from_job TEXT NOT NULL DEFAULT '',
        prompt TEXT,
        state TEXT NOT NULL CHECK (state IN ({states})),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({failure_kinds})),
        error TEXT NOT NULL DEFAULT '',
        next_target TEXT NOT NULL DEFAULT '',
        result TEXT,
        events_committed INTEGER NOT NULL DEFAULT 0 CHECK (events_committed >= 0),
        content_pruned INTEGER NOT NULL DEFAULT 0 CHECK (content_pruned IN (0, 1)),
        pgid INTEGER,
        plan_json TEXT NOT NULL,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ({attempt_reasons})),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ({states})),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({failure_kinds})),
        replay_safe INTEGER NOT NULL DEFAULT 0 CHECK (replay_safe IN (0, 1)),
        started_at TEXT NOT NULL,
        finished_at TEXT,
        duration_ms INTEGER,
        tok_context_used INTEGER,
        tok_context_window INTEGER,
        tok_input INTEGER,
        tok_output INTEGER,
        tok_cache_read INTEGER,
        tok_cache_write INTEGER,
        steps TEXT,
        UNIQUE (job_id, seq)
    );
    CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ({question_states})),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    );
    CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
    );
    CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    );
    CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX jobs_state_idx ON jobs(state, created_at);
    CREATE INDEX jobs_state_finished_idx ON jobs(state, COALESCE(finished_at, updated_at));
    CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
    CREATE INDEX attempts_job_idx ON attempts(job_id, seq);
    CREATE INDEX questions_job_idx ON questions(job_id, state);
    PRAGMA user_version=3;
    """


def _make_v3_db(path: Path, *, wal: bool) -> None:
    """Create a populated v3 database with existing attempt rows and optional WAL sidecars."""
    scratch = path.parent / ".scratch-v3"
    scratch.mkdir()
    db_file = scratch / "refract.db"
    with closing(sqlite3.connect(db_file)) as conn:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(_v3_ddl())
        conn.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
        plan = json.dumps({"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []})
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
            "VALUES ('j1', 'p1', 'worker', 'default', 's1', 'do work', 'succeeded', ?, 'now', 'now')",
            (plan,),
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, duration_ms, tok_input, steps) "
            "VALUES (10, 'j1', 1, 'initial', 't1', 'claude', 'm1', 'succeeded', 'now', 120, 42, '[{\"title\":\"Step\",\"status\":\"done\"}]')"
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, duration_ms, tok_input, steps) "
            "VALUES (11, 'j1', 2, 'retry', 't1', 'claude', 'm1', 'succeeded', 'now', 80, 12, NULL)"
        )
        conn.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"refract.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(db_file)) as conn:
            conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(db_file, path)
    shutil.rmtree(scratch)


def _normalize_sql(sql: str, *, strip_punctuation_ws: bool = False) -> str:
    collapsed = " ".join(sql.split())
    if strip_punctuation_ws:
        return re.sub(r"\s*([(),])\s*", r"\1", collapsed)
    return collapsed


def _schema_snapshot(connection: sqlite3.Connection) -> list[tuple[str, str, str, str | None]]:
    rows = connection.execute(
        "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name"
    ).fetchall()
    return [
        (
            row[0],
            row[1],
            row[2],
            _normalize_sql(row[3], strip_punctuation_ws=(row[0] == "table" and row[1] in {"jobs", "checkpoints"}))
            if row[3] is not None
            else None,
        )
        for row in rows
    ]


def _table_infos(connection: sqlite3.Connection) -> dict[str, list[tuple]]:
    return {
        table: [tuple(row) for row in connection.execute(f"PRAGMA table_info({table})").fetchall()]
        for table in sorted(tables(connection))
    }


def _assert_matches_fresh_schema(migrated: sqlite3.Connection, tmp_path: Path) -> None:
    fresh_path = tmp_path / "fresh-current.db"
    schema.initialize(fresh_path)
    with closing(sqlite3.connect(fresh_path)) as fresh:
        assert _schema_snapshot(migrated) == _schema_snapshot(fresh)
        assert _table_infos(migrated) == _table_infos(fresh)


def _v4_ddl() -> str:
    """Authentic DDL for historical schema v4: v3 plus attempts.reasoning, with the 4 old attempt reasons."""
    ddl = _v3_ddl()
    reasoning = "steps TEXT,\n        reasoning TEXT NOT NULL DEFAULT '',\n        UNIQUE"
    assert "steps TEXT,\n        UNIQUE" in ddl
    return ddl.replace("steps TEXT,\n        UNIQUE", reasoning).replace("PRAGMA user_version=3", "PRAGMA user_version=4")


def _make_v4_db(path: Path, *, wal: bool) -> None:
    """Create a populated v4 database with attempts, linked and unlinked questions, and optional WAL sidecars."""
    scratch = path.parent / ".scratch-v4"
    scratch.mkdir()
    db_file = scratch / "refract.db"
    with closing(sqlite3.connect(db_file)) as conn:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(_v4_ddl())
        conn.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
        plan = json.dumps({"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []})
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
            "VALUES ('j1', 'p1', 'worker', 'default', 's1', 'do work', 'running', ?, 'now', 'now')",
            (plan,),
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, failure_kind, replay_safe, "
            "started_at, finished_at, duration_ms, tok_input, steps, reasoning) "
            "VALUES (10, 'j1', 1, 'initial', 't1', 'claude', 'm1', 'failed', 'transient', 1, 'now', 'later', 120, 42, "
            "'[{\"title\":\"Step\",\"status\":\"done\"}]', 'first reasoning')"
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, reasoning) "
            "VALUES (11, 'j1', 2, 'fallback', 't2', 'codex', NULL, 'running', 'now', '')"
        )
        conn.execute(
            "INSERT INTO questions(id, job_id, attempt_id, text, state, answer, asked_at, answered_at) "
            "VALUES (20, 'j1', 10, 'proceed?', 'answered', 'yes', 'now', 'later')"
        )
        conn.execute(
            "INSERT INTO questions(id, job_id, attempt_id, text, state, asked_at) "
            "VALUES (21, 'j1', 11, 'which file?', 'open', 'now')"
        )
        conn.execute("INSERT INTO questions(id, job_id, attempt_id, text, state, asked_at) VALUES (22, 'j1', NULL, 'loose', 'open', 'now')")
        conn.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"refract.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(db_file)) as conn:
            conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(db_file, path)
    shutil.rmtree(scratch)


def _v5_ddl() -> str:
    """Authentic DDL for historical schema v5: v4 plus `resume` in attempts.reason CHECK, without jobs.dismissed."""
    ddl = _v4_ddl()
    old_reasons = _in_sql(_V4_ATTEMPT_REASONS)
    new_reasons = _in_sql(schema.ATTEMPT_REASONS)
    assert old_reasons in ddl
    return ddl.replace(old_reasons, new_reasons).replace("PRAGMA user_version=4", "PRAGMA user_version=5")


def _make_v5_db(path: Path, *, wal: bool) -> None:
    """Create a populated v5 database with jobs, resume attempts, questions, and optional WAL sidecars."""
    scratch = path.parent / ".scratch-v5"
    scratch.mkdir()
    db_file = scratch / "refract.db"
    with closing(sqlite3.connect(db_file)) as conn:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(_v5_ddl())
        conn.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
        plan = json.dumps({"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []})
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
            "VALUES ('j1', 'p1', 'worker', 'default', 's1', 'do work', 'failed', ?, 'now', 'now')",
            (plan,),
        )
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) "
            "VALUES ('j2', 'p1', 'worker', 'default', 's1', 'more', 'succeeded', ?, 'now', 'now')",
            (plan,),
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, reasoning) "
            "VALUES (10, 'j1', 1, 'resume', 't1', 'claude', 'm1', 'failed', 'now', 'high')"
        )
        conn.execute(
            "INSERT INTO questions(id, job_id, attempt_id, text, state, asked_at) "
            "VALUES (20, 'j1', 10, 'proceed?', 'open', 'now')"
        )
        conn.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"refract.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(db_file)) as conn:
            conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(db_file, path)
    shutil.rmtree(scratch)


def _rows(connection: sqlite3.Connection, table: str) -> list[dict]:
    connection.row_factory = sqlite3.Row
    return [dict(row) for row in connection.execute(f"SELECT * FROM {table} ORDER BY id").fetchall()]


def _v6_ddl() -> str:
    """Authentic DDL for historical schema v6: v5 plus jobs.dismissed, without attempts.new_session."""
    ddl = _v5_ddl()
    old = "updated_at TEXT NOT NULL\n    );\n    CREATE TABLE attempts"
    assert old in ddl
    dismissed = (
        "updated_at TEXT NOT NULL,\n        dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))\n"
        "    );\n    CREATE TABLE attempts"
    )
    return ddl.replace(old, dismissed).replace("PRAGMA user_version=5", "PRAGMA user_version=6")


def _make_v6_db(path: Path, *, wal: bool) -> None:
    """Create a populated v6 database with attempt rows, a linked question, and optional WAL sidecars."""
    scratch = path.parent / ".scratch-v6"
    scratch.mkdir()
    db_file = scratch / "refract.db"
    with closing(sqlite3.connect(db_file)) as conn:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(_v6_ddl())
        conn.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
        plan = json.dumps({"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []})
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at, dismissed) "
            "VALUES ('j1', 'p1', 'worker', 'default', 's1', 'do work', 'failed', ?, 'now', 'now', 1)",
            (plan,),
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, reasoning) "
            "VALUES (10, 'j1', 1, 'initial', 't1', 'claude', 'm1', 'failed', 'now', 'high')"
        )
        conn.execute(
            "INSERT INTO attempts(id, job_id, seq, reason, target, backend, model, state, started_at, reasoning) "
            "VALUES (11, 'j1', 2, 'resume', 't1', 'claude', 'm1', 'failed', 'now', '')"
        )
        conn.execute(
            "INSERT INTO questions(id, job_id, attempt_id, text, state, asked_at) "
            "VALUES (20, 'j1', 10, 'proceed?', 'open', 'now')"
        )
        conn.commit()
        if wal:
            for suffix in ("", "-wal", "-shm"):
                shutil.copyfile(scratch / f"refract.db{suffix}", Path(f"{path}{suffix}"))
    if not wal:
        with closing(sqlite3.connect(db_file)) as conn:
            conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(db_file, path)
    shutil.rmtree(scratch)


def test_v6_database_migrates_to_v10_with_backup_keeps_new_session_null_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup = tmp_path / "refract.db.6.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup}{suffix}")) == before[suffix]
    with closing(sqlite3.connect(backup)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 6
        old_attempts = _rows(backup_conn, "attempts")
        old_questions = _rows(backup_conn, "questions")

    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        migrated = _rows(conn, "attempts")
        assert [row["new_session"] for row in migrated] == [None, None]
        assert [row["backend_session_id"] for row in migrated] == [None, None]
        assert [{k: v for k, v in row.items() if k not in _ADDED_ATTEMPT_COLUMNS} for row in migrated] == old_attempts
        assert _rows(conn, "questions") == old_questions
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def test_new_session_check_accepts_null_zero_one_and_rejects_other_values(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=False)
    schema.initialize(path)

    with closing(sqlite3.connect(path)) as conn:
        for value in (None, 0, 1):
            conn.execute("UPDATE attempts SET new_session = ? WHERE id = 10", (value,))
            assert conn.execute("SELECT new_session FROM attempts WHERE id = 10").fetchone()[0] == value
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute("UPDATE attempts SET new_session = 2 WHERE id = 10")

    fresh = tmp_path / "fresh.db"
    schema.initialize(fresh)
    with closing(sqlite3.connect(fresh)) as conn:
        seed_job(conn)
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, state, started_at, new_session) "
                "VALUES ('j', 1, 'initial', 't', 'running', 'now', 2)"
            )


def test_v6_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=False)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("ALTER TABLE attempts ADD COLUMN new_session INTEGER")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.6\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.6.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 6


def test_v7_migration_produces_the_frozen_v8_board_schema_with_backup_and_null_job_columns(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=False)
    schema._migrate_v6_to_v7(path)
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 7
        old_jobs = [dict(zip([c[0] for c in conn.execute("SELECT * FROM jobs").description], row)) for row in conn.execute("SELECT * FROM jobs")]
    before = digest(path)

    schema._migrate_v7_to_v8(path)

    assert digest(tmp_path / "refract.db.7.bak") == before
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 8
        assert tables(conn) == V8_BOARD_TABLES | V3_TABLES
        job_columns = [row[1] for row in conn.execute("PRAGMA table_info(jobs)")]
        assert job_columns[-2:] == ["board_id", "phase"]
        assert "owner" not in job_columns
        assert "workspace_root" not in job_columns
        assert "summary" not in {row[1] for row in conn.execute("PRAGMA table_info(phases)")}
        assert "source" not in {row[1] for row in conn.execute("PRAGMA table_info(checkpoints)")}
        migrated = _rows(conn, "jobs")
        assert [row.pop("board_id") for row in migrated] == [None]
        assert [row.pop("phase") for row in migrated] == [None]
        assert migrated == old_jobs
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        conn.execute("INSERT INTO boards(id, project_id, slug, status, created_at, updated_at) VALUES ('b', 'p1', 's', 'ACTIVE', 'now', 'now')")
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute(
                "INSERT INTO posts(board_id, author_kind, kind, body, created_at) VALUES ('b', 'job', 'result', 'x', 'now')"
            )
        for frozen_status in ("waiting", "accepted"):
            with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
                conn.execute(
                    "INSERT INTO phases(board_id, number, status, updated_at) VALUES ('b', 1, ?, 'now')",
                    (frozen_status,),
                )


def test_v7_database_migrates_through_v8_to_v12_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=False)
    schema._migrate_v6_to_v7(path)

    schema.initialize(path)

    assert (tmp_path / "refract.db.7.bak").exists()
    assert (tmp_path / "refract.db.8.bak").exists()
    assert (tmp_path / "refract.db.9.bak").exists()
    assert (tmp_path / "refract.db.10.bak").exists()
    assert (tmp_path / "refract.db.11.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert tables(conn) == CURRENT_TABLES
        assert [row["owner"] for row in _rows(conn, "jobs")] == ["daemon"]
        assert [row["workspace_root"] for row in _rows(conn, "jobs")] == [None]
        assert [row["session_key"] for row in _rows(conn, "jobs")] == [None]
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def test_v7_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v6_db(path, wal=False)
    schema._migrate_v6_to_v7(path)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("CREATE TABLE boards (id TEXT)")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.7\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 7
        assert "board_id" not in {row[1] for row in conn.execute("PRAGMA table_info(jobs)")}


def test_v5_database_migrates_to_v10_with_backup_sets_dismissed_zero_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v5_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup = tmp_path / "refract.db.5.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup}{suffix}")) == before[suffix]
    with closing(sqlite3.connect(backup)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 5
        old_jobs = _rows(backup_conn, "jobs")
        old_attempts = _rows(backup_conn, "attempts")

    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        migrated_jobs = _rows(conn, "jobs")
        assert [row["dismissed"] for row in migrated_jobs] == [0, 0]
        assert [{k: v for k, v in row.items() if k not in {"dismissed", "board_id", "phase", "owner", "workspace_root", "session_key"}} for row in migrated_jobs] == old_jobs
        migrated_attempts = _rows(conn, "attempts")
        assert {row["new_session"] for row in migrated_attempts} == {None}
        assert [{k: v for k, v in row.items() if k not in _ADDED_ATTEMPT_COLUMNS} for row in migrated_attempts] == old_attempts
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def test_migrated_v6_jobs_check_accepts_zero_one_and_rejects_other_dismissed_values(tmp_path):
    path = tmp_path / "refract.db"
    _make_v5_db(path, wal=False)
    schema.initialize(path)

    with closing(sqlite3.connect(path)) as conn:
        conn.execute("UPDATE jobs SET dismissed = 1 WHERE id = 'j1'")
        assert conn.execute("SELECT dismissed FROM jobs WHERE id = 'j1'").fetchone()[0] == 1
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute("UPDATE jobs SET dismissed = 2 WHERE id = 'j1'")


def test_v5_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v5_db(path, wal=False)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("ALTER TABLE jobs ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.5\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.5.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 5


def test_v4_database_migrates_to_v10_with_backup_keeps_rows_and_links_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v4_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup = tmp_path / "refract.db.4.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup}{suffix}")) == before[suffix]
    with closing(sqlite3.connect(backup)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 4
        old_attempts = _rows(backup_conn, "attempts")
        old_questions = _rows(backup_conn, "questions")
    assert [row["id"] for row in old_attempts] == [10, 11]
    assert (tmp_path / "refract.db.5.bak").exists()

    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert [row["dismissed"] for row in _rows(conn, "jobs")] == [0]
        migrated_attempts = _rows(conn, "attempts")
        assert {row["new_session"] for row in migrated_attempts} == {None}
        assert [{k: v for k, v in row.items() if k not in _ADDED_ATTEMPT_COLUMNS} for row in migrated_attempts] == old_attempts
        assert _rows(conn, "questions") == old_questions
        assert [row["attempt_id"] for row in old_questions] == [10, 11, None]
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def test_migrated_v5_attempts_check_accepts_resume_and_rejects_unknown_reasons(tmp_path):
    path = tmp_path / "refract.db"
    _make_v4_db(path, wal=False)
    schema.initialize(path)

    with closing(sqlite3.connect(path)) as conn:
        conn.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j1', 3, 'resume', 't2', 'running', 'now')"
        )
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j1', 4, 'bogus', 't2', 'running', 'now')"
            )


def test_fresh_database_accepts_the_resume_attempt_reason(tmp_path):
    pool = open_pool(tmp_path)
    try:
        seed_job(pool.connection)
        pool.connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'resume', 't', 'running', 'now')"
        )
        assert pool.connection.execute("SELECT reason FROM attempts").fetchone()[0] == "resume"
    finally:
        pool.close()


def test_v4_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v4_db(path, wal=False)
    with closing(sqlite3.connect(path)) as conn:
        # A row that the v5 CHECK rejects makes the copy back into the new attempts table fail after the drop.
        conn.execute("PRAGMA ignore_check_constraints=ON")
        conn.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j1', 3, 'bogus', 't2', 'failed', 'now')"
        )
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.4\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.4.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 4
        assert conn.execute("SELECT COUNT(*) FROM attempts").fetchone()[0] == 3
        assert conn.execute("SELECT attempt_id FROM questions WHERE id=20").fetchone()[0] == 10


def test_v3_database_migrates_to_v10_with_backup_preserves_attempt_rows_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v3_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup = tmp_path / "refract.db.3.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup}{suffix}")) == before[suffix]
    with closing(sqlite3.connect(backup)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 3

    with closing(sqlite3.connect(path)) as conn:
        conn.row_factory = sqlite3.Row
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert [row["dismissed"] for row in _rows(conn, "jobs")] == [0]
        rows = [dict(row) for row in conn.execute("SELECT * FROM attempts ORDER BY seq").fetchall()]
        assert [row["id"] for row in rows] == [10, 11]
        assert [row["reasoning"] for row in rows] == ["", ""]
        assert rows[0]["steps"] == '[{"title":"Step","status":"done"}]'
        assert rows[1]["steps"] is None
        _assert_matches_fresh_schema(conn, tmp_path)


def test_v3_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v3_db(path, wal=False)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("ALTER TABLE attempts ADD COLUMN reasoning TEXT NOT NULL DEFAULT ''")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.3\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.3.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 3


def test_v2_database_migrates_to_v10_with_backup_preserves_rows_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v2_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup = tmp_path / "refract.db.2.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup}{suffix}")) == before[suffix]
    with closing(sqlite3.connect(backup)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 2
        assert backup_conn.execute("SELECT title FROM cards WHERE id='c1'").fetchone()[0] == "Card title"
    backup_v3 = tmp_path / "refract.db.3.bak"
    assert backup_v3.exists()
    with closing(sqlite3.connect(backup_v3)) as backup_conn:
        assert backup_conn.execute("PRAGMA user_version").fetchone()[0] == 3

    with closing(sqlite3.connect(path)) as conn:
        conn.row_factory = sqlite3.Row
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert tables(conn) == CURRENT_TABLES
        assert conn.execute("SELECT id, root FROM projects").fetchall()[0]["root"] == "/repo"
        assert {row["id"]: row["agent"] for row in conn.execute("SELECT id, agent FROM jobs")} == {
            "j1": "worker",
            "j2": "review",
            "j3": "advise",
            "j4": "general",
        }
        assert {row["dismissed"] for row in conn.execute("SELECT dismissed FROM jobs")} == {0}
        attempt = dict(conn.execute("SELECT * FROM attempts WHERE id=10").fetchone())
        assert attempt["job_id"] == "j1"
        assert attempt["model"] == "m1"
        assert attempt["tok_input"] == 42
        assert attempt["steps"] is None
        assert attempt["reasoning"] == ""
        question = dict(conn.execute("SELECT * FROM questions WHERE id=20").fetchone())
        assert (question["job_id"], question["attempt_id"], question["answer"]) == ("j1", 10, "yes")
        assert {row["agent"] for row in conn.execute("SELECT agent FROM session_routes")} == {
            "worker", "review", "advise", "general",
        }
        assert {row["agent"] for row in conn.execute("SELECT agent FROM backend_sessions")} == {
            "worker", "review", "advise", "general",
        }
        health = dict(conn.execute("SELECT * FROM target_health WHERE target_id='t1'").fetchone())
        assert (health["consecutive_failures"], health["cooldown_s"], health["probe_job_id"]) == (2, 60, "j1")
        _assert_matches_fresh_schema(conn, tmp_path)


def test_v2_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v2_db(path, wal=False)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("ALTER TABLE attempts ADD COLUMN steps TEXT")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.2\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.2.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 2
        assert {"cards", "card_jobs", "card_moves"}.issubset(tables(conn))
        assert conn.execute("SELECT COUNT(*) FROM cards").fetchone()[0] == 1
        assert conn.execute("SELECT COUNT(*) FROM card_jobs").fetchone()[0] == 1
        assert conn.execute("SELECT COUNT(*) FROM card_moves").fetchone()[0] == 1


def test_migrate_v1_to_v2_writes_literal_version_2_and_resumes_to_v10(tmp_path):
    path = tmp_path / "refract.db"
    _make_v1_db(path, wal=False)

    schema._migrate_v1_to_v2(path)

    assert (tmp_path / "refract.db.1.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 2
        assert "cards" in tables(conn)

    schema.initialize(path)

    assert (tmp_path / "refract.db.2.bak").exists()
    assert (tmp_path / "refract.db.3.bak").exists()
    assert (tmp_path / "refract.db.4.bak").exists()
    assert (tmp_path / "refract.db.5.bak").exists()
    assert (tmp_path / "refract.db.6.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert tables(conn) == CURRENT_TABLES


def test_v1_database_migrates_to_v12_with_mapped_values_backups_and_preserves_rows(tmp_path):
    path = tmp_path / "refract.db"
    _make_v1_db(path, wal=True)
    before = {suffix: digest(Path(f"{path}{suffix}")) for suffix in ("", "-wal", "-shm")}

    schema.initialize(path)

    backup_v1 = tmp_path / "refract.db.1.bak"
    for suffix in ("", "-wal", "-shm"):
        assert digest(Path(f"{backup_v1}{suffix}")) == before[suffix]
    backup_v2 = tmp_path / "refract.db.2.bak"
    assert backup_v2.exists()
    with closing(sqlite3.connect(backup_v2)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 2
    backup_v3 = tmp_path / "refract.db.3.bak"
    assert backup_v3.exists()
    with closing(sqlite3.connect(backup_v3)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 3

    with closing(sqlite3.connect(path)) as conn:
        conn.row_factory = sqlite3.Row
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert tables(conn) == CURRENT_TABLES
        expected = {
            "j1": "worker",
            "j2": "review",
            "j3": "advise",
            "j4": "general",
        }
        job_rows = {row["id"]: row for row in conn.execute("SELECT id, agent, plan_json, dismissed FROM jobs")}
        assert {jid: row["agent"] for jid, row in job_rows.items()} == expected
        assert {jid: row["dismissed"] for jid, row in job_rows.items()} == {jid: 0 for jid in expected}
        for jid, expected_agent in expected.items():
            plan = json.loads(job_rows[jid]["plan_json"])
            assert "workflow" not in plan
            assert plan["agent"] == expected_agent

        sr_agents = {row["agent"] for row in conn.execute("SELECT agent FROM session_routes")}
        bs_agents = {row["agent"] for row in conn.execute("SELECT agent FROM backend_sessions")}
        assert sr_agents == set(expected.values())
        assert bs_agents == set(expected.values())

        sr_pk = [row["name"] for row in conn.execute("PRAGMA table_info(session_routes)") if row["pk"]]
        bs_pk = [row["name"] for row in conn.execute("PRAGMA table_info(backend_sessions)") if row["pk"]]
        assert sr_pk == ["project_id", "session", "agent"]
        assert bs_pk == ["project_id", "session", "agent", "target_key"]

        attempt = dict(conn.execute("SELECT * FROM attempts WHERE id=10").fetchone())
        assert (attempt["job_id"], attempt["model"], attempt["tok_input"], attempt["steps"], attempt["reasoning"]) == (
            "j1", "m1", 42, None, "",
        )
        question = dict(conn.execute("SELECT * FROM questions WHERE id=20").fetchone())
        assert (question["job_id"], question["attempt_id"], question["answer"]) == ("j1", 10, "yes")
        health = dict(conn.execute("SELECT * FROM target_health WHERE target_id='t1'").fetchone())
        assert (health["consecutive_failures"], health["cooldown_s"], health["probe_job_id"]) == (2, 60, "j1")
        _assert_matches_fresh_schema(conn, tmp_path)


def test_v1_migration_failure_rolls_back_and_names_backup(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    _make_v1_db(path, wal=False)
    before = digest(path)

    def boom(*_args, **_kwargs):
        raise RuntimeError("injected migration failure")

    monkeypatch.setattr(schema, "_rewrite_plan_json", boom)
    with pytest.raises(RuntimeError, match=r"refract\.db\.1\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.1.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 1
        cols = [row[1] for row in conn.execute("PRAGMA table_info(jobs)")]
        assert "workflow" in cols and "agent" not in cols


def test_fresh_and_existing_databases_have_stats_index_without_bumping_version(tmp_path):
    path = tmp_path / "refract.db"
    schema.initialize(path)
    with closing(sqlite3.connect(path)) as conn:
        indexes = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='jobs'")}
        assert "jobs_state_idx" in indexes
        assert "jobs_state_finished_idx" in indexes
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        conn.execute("DROP INDEX jobs_state_finished_idx")
        conn.commit()
        after_drop = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='jobs'")}
        assert "jobs_state_finished_idx" not in after_drop

    schema.initialize(path)
    with closing(sqlite3.connect(path)) as conn:
        indexes = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='jobs'")}
        assert "jobs_state_idx" in indexes
        assert "jobs_state_finished_idx" in indexes
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
    assert [p.name for p in tmp_path.iterdir() if ".bak" in p.name] == []


def test_v1_migration_creates_stats_index_without_bumping_version(tmp_path):
    path = tmp_path / "refract.db"
    _make_v1_db(path, wal=False)
    schema.initialize(path)
    with closing(sqlite3.connect(path)) as conn:
        indexes = {row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='jobs'")}
        assert "jobs_state_finished_idx" in indexes
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION


def test_probe_version_retries_permission_error_from_pending_wal_delete(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    path.write_bytes(b"x")
    calls: list[int] = []

    def flaky_copy(_path: Path) -> int:
        calls.append(1)
        if len(calls) == 1:
            raise PermissionError(13, "Permission denied")
        return 5

    monkeypatch.setattr(schema, "_probe_scratch_copy", flaky_copy)
    assert schema._probe_version(path) == 5
    assert len(calls) == 2


def test_probe_version_raises_permission_error_after_three_attempts(tmp_path, monkeypatch):
    path = tmp_path / "refract.db"
    path.write_bytes(b"x")
    calls: list[int] = []

    def denied_copy(_path: Path) -> int:
        calls.append(1)
        raise PermissionError(13, "Permission denied")

    monkeypatch.setattr(schema, "_probe_scratch_copy", denied_copy)
    with pytest.raises(PermissionError):
        schema._probe_version(path)
    assert len(calls) == 3


_V8_STATE = {
    "current_phase": 2,
    "next_action": "review phase 2",
    "completed_phases": [{"phase": 1, "summary": "Store landed"}, {"phase": 2, "summary": "Tools landed"}],
    "debt": [
        {"phase": 1, "item": "Add an index", "owner": "user"},
        {"phase": 3, "item": "Document it", "owner": "coordinator"},
    ],
}
_V8_OTHER_STATE = {"next_action": "idle"}


def _make_v8_db(path: Path, *, other_state: dict | None = None) -> None:
    """Create a populated v8 database: 2 boards, jobs, sparse post IDs with mentions, read cursors, claims, checkpoints."""
    _make_v6_db(path, wal=False)
    schema._migrate_v6_to_v7(path)
    schema._migrate_v7_to_v8(path)
    with closing(sqlite3.connect(path)) as conn:
        insert_board = (
            "INSERT INTO boards(id, project_id, slug, status, revision, state_json, created_at, updated_at) "
            "VALUES (?, 'p1', ?, 'ACTIVE', 4, ?, 't0', 't1')"
        )
        conn.execute(insert_board, ("b1", "plan", json.dumps(_V8_STATE)))
        conn.execute(insert_board, ("b2", "other", json.dumps(other_state or _V8_OTHER_STATE)))
        for board, number in (("b1", 1), ("b1", 2), ("b1", 3), ("b2", 1)):
            conn.execute(
                "INSERT INTO phases(board_id, number, title, status, updated_at) VALUES (?, ?, ?, 'todo', 't1')",
                (board, number, f"Phase {number}"),
            )
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at, board_id, phase) "
            "VALUES ('j2', 'p1', 'worker', 'default', 's1', 'work', 'succeeded', '{}', 'now', 'now', 'b1', 1)"
        )
        for post_id, board, phase, kind in (
            (3, "b1", 1, "prompt"), (7, "b1", 1, "note"), (12, "b1", None, "journal"), (20, "b2", 1, "decision"),
        ):
            conn.execute(
                "INSERT INTO posts(id, board_id, phase, author_kind, author_job_id, kind, body, created_at) "
                "VALUES (?, ?, ?, 'job', 'j2', ?, ?, ?)",
                (post_id, board, phase, kind, f"body {post_id}", f"t{post_id}"),
            )
        conn.executemany(
            "INSERT INTO mentions(post_id, target) VALUES (?, ?)",
            [(7, "phase:2"), (7, "role:review"), (12, "all"), (20, "job:j2")],
        )
        conn.executemany(
            "INSERT INTO board_reads(board_id, reader, last_post_id) VALUES (?, ?, ?)",
            [("b1", "job:j2", 7), ("b1", "coordinator", 12)],
        )
        conn.execute("INSERT INTO claims(board_id, phase, path, path_key) VALUES ('b1', 1, 'src/a.py', 'src/a.py')")
        conn.execute(
            "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at) "
            "VALUES ('c1', 'b1', 1, 'base', 'sha', 1, 2, 't1')"
        )
        conn.commit()


def _dump(connection: sqlite3.Connection, query: str) -> list[tuple]:
    return [tuple(row) for row in connection.execute(query).fetchall()]


def test_v8_database_migrates_to_v10_keeping_rows_and_moving_debt_and_completed_phases_into_rows(tmp_path):
    path = tmp_path / "refract.db"
    _make_v8_db(path)
    before = digest(path)
    with closing(sqlite3.connect(path)) as conn:
        old = {
            "posts": _dump(conn, "SELECT * FROM posts ORDER BY id"),
            "mentions": _dump(conn, "SELECT * FROM mentions ORDER BY post_id, target"),
            "reads": _dump(conn, "SELECT * FROM board_reads ORDER BY board_id, reader"),
            "claims": _dump(conn, "SELECT * FROM claims"),
            "checkpoints": _dump(conn, "SELECT * FROM checkpoints"),
            "jobs": _dump(conn, "SELECT * FROM jobs ORDER BY id"),
            "attempts": _dump(conn, "SELECT * FROM attempts ORDER BY id"),
            "phases": _dump(conn, "SELECT board_id, number, title, status, updated_at FROM phases ORDER BY board_id, number"),
        }
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 8

    schema.initialize(path)

    assert digest(tmp_path / "refract.db.8.bak") == before
    assert (tmp_path / "refract.db.9.bak").exists()
    assert (tmp_path / "refract.db.10.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        assert _dump(conn, "SELECT owner, workspace_root, session_key FROM jobs ORDER BY id") == [
            ("daemon", None, None), ("daemon", None, None),
        ]
        assert _dump(conn, "SELECT * FROM posts ORDER BY id") == old["posts"]
        assert _dump(conn, "SELECT * FROM mentions ORDER BY post_id, target") == old["mentions"]
        assert _dump(conn, "SELECT * FROM board_reads ORDER BY board_id, reader") == old["reads"]
        assert _dump(conn, "SELECT * FROM claims") == old["claims"]
        assert [row[:-2] for row in _dump(conn, "SELECT * FROM checkpoints")] == old["checkpoints"]
        assert _dump(conn, "SELECT source FROM checkpoints") == [("checkout",)]
        assert [row[:-1] for row in _dump(conn, "SELECT * FROM attempts ORDER BY id")] == old["attempts"]
        assert {row[0] for row in _dump(conn, "SELECT backend_session_id FROM attempts")} == {None}
        jobs = _dump(conn, "SELECT * FROM jobs ORDER BY id")
        assert [row[:-3] for row in jobs] == old["jobs"]
        assert _dump(
            conn, "SELECT board_id, number, title, status, updated_at FROM phases ORDER BY board_id, number"
        ) == old["phases"]
        assert _dump(conn, "SELECT board_id, number, summary, spec_status, quality_status FROM phases ORDER BY board_id, number") == [
            ("b1", 1, "Store landed", None, None),
            ("b1", 2, "Tools landed", None, None),
            ("b1", 3, None, None, None),
            ("b2", 1, None, None, None),
        ]
        assert _dump(conn, "SELECT id, board_id, phase, item, owner FROM board_debt ORDER BY id") == [
            (1, "b1", 1, "Add an index", "user"),
            (2, "b1", 3, "Document it", "coordinator"),
        ]
        assert all(row[0] for row in conn.execute("SELECT created_at FROM board_debt"))
        states = {row[0]: json.loads(row[1]) for row in conn.execute("SELECT id, state_json FROM boards")}
        assert states == {
            "b1": {"current_phase": 2, "next_action": "review phase 2"},
            "b2": _V8_OTHER_STATE,
        }
        assert _dump(conn, "SELECT id, revision FROM boards ORDER BY id") == [("b1", 4), ("b2", 4)]
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)
        # The rebuilt posts table keeps appending after the highest ID, and the new index is live.
        conn.execute(
            "INSERT INTO posts(board_id, author_kind, author_job_id, kind, body, created_at) "
            "VALUES ('b1', 'job', 'j2', 'result', 'done', 't')"
        )
        assert conn.execute("SELECT MAX(id) FROM posts").fetchone()[0] == 21
        with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
            conn.execute(
                "INSERT INTO posts(board_id, author_kind, author_job_id, kind, body, created_at) "
                "VALUES ('b1', 'job', 'j2', 'result', 'again', 't')"
            )


def test_v8_migration_of_a_database_without_debt_keys_leaves_state_untouched(tmp_path):
    path = tmp_path / "refract.db"
    _make_v8_db(path)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("UPDATE boards SET state_json = '{}' WHERE id = 'b1'")
        conn.commit()

    schema.initialize(path)

    with closing(sqlite3.connect(path)) as conn:
        assert _dump(conn, "SELECT id, state_json FROM boards ORDER BY id") == [
            ("b1", "{}"), ("b2", json.dumps(_V8_OTHER_STATE)),
        ]
        assert conn.execute("SELECT COUNT(*) FROM board_debt").fetchone()[0] == 0


@pytest.mark.parametrize(
    "bad_state",
    [
        {"debt": [{"phase": 9, "item": "Lost", "owner": "user"}]},
        {"debt": ["not an object"]},
        {"debt": [{"phase": 1, "item": "", "owner": "user"}]},
        {"debt": "not a list"},
        {"completed_phases": [{"phase": 9, "summary": "Lost"}]},
        {"completed_phases": [{"phase": 1}]},
    ],
)
def test_v8_migration_with_a_bad_state_entry_rolls_back_everything_and_names_backup(tmp_path, bad_state):
    path = tmp_path / "refract.db"
    _make_v8_db(path, other_state=bad_state)
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.8\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.8.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 8
        assert "board_debt" not in tables(conn)
        assert "owner" not in {row[1] for row in conn.execute("PRAGMA table_info(jobs)")}
        assert json.loads(conn.execute("SELECT state_json FROM boards WHERE id = 'b1'").fetchone()[0]) == _V8_STATE


def _seed_board(connection: sqlite3.Connection) -> None:
    connection.execute(
        "INSERT INTO boards(id, project_id, slug, status, state_json, created_at, updated_at) "
        "VALUES ('b', 'p', 'plan', 'ACTIVE', '{}', 'now', 'now')"
    )
    connection.execute("INSERT INTO phases(board_id, number, updated_at) VALUES ('b', 1, 'now')")


def _insert_post(connection: sqlite3.Connection, kind: str, author_job_id: str | None = "j") -> None:
    connection.execute(
        "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) "
        "VALUES ('b', 1, 'job', ?, ?, 'x', 'now')",
        (author_job_id, kind),
    )


def test_posts_accept_the_v9_kinds_and_allow_one_result_post_for_each_job(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        seed_job(connection)
        seed_job(connection, "k")
        _seed_board(connection)
        for kind in ("result", "question", "answer"):
            _insert_post(connection, kind, "k")
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            _insert_post(connection, "chat")
        with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
            _insert_post(connection, "result", "k")
        _insert_post(connection, "result", "j")
        _insert_post(connection, "result", None)
        _insert_post(connection, "result", None)
        _insert_post(connection, "question", "k")
        assert connection.execute("SELECT COUNT(*) FROM posts WHERE kind = 'result'").fetchone()[0] == 4
    finally:
        pool.close()


def test_jobs_owner_defaults_to_daemon_and_accepts_only_daemon_or_host(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        seed_job(connection)
        assert connection.execute("SELECT owner FROM jobs WHERE id = 'j'").fetchone()[0] == "daemon"
        connection.execute("UPDATE jobs SET owner = 'host' WHERE id = 'j'")
        for value in ("other", "", "Host"):
            with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
                connection.execute("UPDATE jobs SET owner = ? WHERE id = 'j'", (value,))
        with pytest.raises(sqlite3.IntegrityError, match="NOT NULL"):
            connection.execute("UPDATE jobs SET owner = NULL WHERE id = 'j'")
    finally:
        pool.close()


def test_phase_statuses_check_review_values_and_debt_rows_cascade_with_their_phase_and_board(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        seed_job(connection)
        _seed_board(connection)
        for column in ("spec_status", "quality_status"):
            for value in ("PASS", "PASS_WITH_DEBT", "FAIL", None):
                connection.execute(f"UPDATE phases SET {column} = ? WHERE board_id = 'b'", (value,))
            with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
                connection.execute(f"UPDATE phases SET {column} = 'pass' WHERE board_id = 'b'")
        insert_debt = "INSERT INTO board_debt(board_id, phase, item, owner, created_at) VALUES ('b', ?, 'i', 'user', 'now')"
        with pytest.raises(sqlite3.IntegrityError, match="FOREIGN KEY"):
            connection.execute(insert_debt, (9,))
        connection.execute(insert_debt, (1,))
        connection.execute("DELETE FROM boards WHERE id = 'b'")
        assert connection.execute("SELECT COUNT(*) FROM board_debt").fetchone()[0] == 0
    finally:
        pool.close()


def test_v9_database_migrates_to_v12_with_backup_keeps_rows_and_adds_null_backend_session_ids(tmp_path):
    path = tmp_path / "refract.db"
    _make_v8_db(path)
    schema.migrate_v8_to_v9(path)
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 9
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            conn.execute(
                "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) "
                "VALUES ('b1', 1, 'job', 'j2', 'handoff', 'h', 't')"
            )
        old_attempts = _rows(conn, "attempts")
    before = digest(path)

    schema.initialize(path)

    assert digest(tmp_path / "refract.db.9.bak") == before
    assert (tmp_path / "refract.db.10.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        migrated = _rows(conn, "attempts")
        assert [row["backend_session_id"] for row in migrated] == [None, None]
        assert [{k: v for k, v in row.items() if k != "backend_session_id"} for row in migrated] == old_attempts
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def _make_v10_db(path: Path) -> None:
    """Create a populated schema 10 database with jobs, boards, phases, posts, mentions, checkpoints, and debt."""
    _make_v8_db(path)
    schema.migrate_v8_to_v9(path)
    schema._migrate_v9_to_v10(path)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute(
            "INSERT INTO posts(id, board_id, phase, author_kind, author_job_id, kind, body, created_at) "
            "VALUES (25, 'b1', 1, 'job', 'j2', 'result', 'done', 't25')"
        )
        conn.execute("INSERT INTO mentions(post_id, target) VALUES (25, 'role:coordinator')")
        conn.commit()


def test_v10_database_migrates_through_v11_to_v12_with_backup_keeps_every_row_and_matches_fresh_schema(tmp_path):
    path = tmp_path / "refract.db"
    _make_v10_db(path)
    before = digest(path)
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 10
        old = {
            "jobs": _dump(conn, "SELECT * FROM jobs ORDER BY id"),
            "boards": _dump(conn, "SELECT * FROM boards ORDER BY id"),
            "phases": _dump(conn, "SELECT * FROM phases ORDER BY board_id, number"),
            "posts": _dump(conn, "SELECT * FROM posts ORDER BY id"),
            "mentions": _dump(conn, "SELECT * FROM mentions ORDER BY post_id, target"),
            "checkpoints": _dump(conn, "SELECT * FROM checkpoints ORDER BY id"),
            "board_debt": _dump(conn, "SELECT * FROM board_debt ORDER BY id"),
        }

    schema.initialize(path)

    assert digest(tmp_path / "refract.db.10.bak") == before
    assert (tmp_path / "refract.db.11.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == schema.SCHEMA_VERSION
        jobs = _dump(conn, "SELECT * FROM jobs ORDER BY id")
        assert [row[:-2] for row in jobs] == old["jobs"]
        assert [row[-2:] for row in jobs] == [(None, None)] * len(old["jobs"])
        assert _dump(conn, "SELECT * FROM boards ORDER BY id") == old["boards"]
        assert _dump(conn, "SELECT * FROM phases ORDER BY board_id, number") == old["phases"]
        assert _dump(conn, "SELECT * FROM posts ORDER BY id") == old["posts"]
        assert _dump(conn, "SELECT * FROM mentions ORDER BY post_id, target") == old["mentions"]
        checkpoints = _dump(conn, "SELECT * FROM checkpoints ORDER BY id")
        assert [row[:-2] for row in checkpoints] == old["checkpoints"]
        assert [row[-2] for row in checkpoints] == ["checkout"] * len(old["checkpoints"])
        assert [row[-1] for row in checkpoints] == [None] * len(old["checkpoints"])
        assert _dump(conn, "SELECT * FROM board_debt ORDER BY id") == old["board_debt"]
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)
        conn.execute(
            "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) "
            "VALUES ('b1', 1, 'job', 'j2', 'handoff', 'snap', 't26')"
        )
        assert conn.execute("SELECT MAX(id) FROM posts").fetchone()[0] == 26
        with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
            conn.execute(
                "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) "
                "VALUES ('b1', 1, 'job', 'j2', 'result', 'dup', 't27')"
            )
        conn.execute("UPDATE phases SET status = 'waiting' WHERE board_id = 'b1' AND number = 2")
        conn.execute("UPDATE phases SET status = 'accepted' WHERE board_id = 'b1' AND number = 3")


def test_v10_migration_failure_rolls_back_in_one_transaction_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v10_db(path)
    with closing(sqlite3.connect(path)) as conn:
        conn.execute("PRAGMA ignore_check_constraints = ON")
        conn.execute(
            "INSERT INTO posts(id, board_id, phase, author_kind, author_job_id, kind, body, created_at) "
            "VALUES (99, 'b1', 1, 'job', 'j2', 'bogus', 'bad', 't99')"
        )
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.10\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.10.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 10
        assert "workspaces" not in tables(conn)
        assert "pulls" not in tables(conn)
        assert "workspace_root" not in {row[1] for row in conn.execute("PRAGMA table_info(jobs)")}
        assert not {"source", "paths"} & {row[1] for row in conn.execute("PRAGMA table_info(checkpoints)")}
        assert conn.execute("SELECT COUNT(*) FROM posts").fetchone()[0] == 6
        assert conn.execute("SELECT COUNT(*) FROM mentions").fetchone()[0] == 5
        assert conn.execute("SELECT COUNT(*) FROM board_debt").fetchone()[0] == 2


def _make_v11_db(path: Path) -> None:
    """Create a populated schema 11 database from the populated schema 10 one."""
    _make_v10_db(path)
    schema.migrate_v10_to_v11(path)


def test_v11_database_migrates_to_v12_with_backup_keeps_every_job_and_adds_null_session_keys(tmp_path):
    path = tmp_path / "refract.db"
    _make_v11_db(path)
    before = digest(path)
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 11
        old_jobs = _dump(conn, "SELECT * FROM jobs ORDER BY id")
        old_boards = _dump(conn, "SELECT * FROM boards ORDER BY id")
    assert old_jobs

    schema.initialize(path)

    assert digest(tmp_path / "refract.db.11.bak") == before
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 12
        jobs = _dump(conn, "SELECT * FROM jobs ORDER BY id")
        assert [row[:-1] for row in jobs] == old_jobs
        assert [row[-1] for row in jobs] == [None] * len(old_jobs)
        assert _dump(conn, "SELECT * FROM boards ORDER BY id") == old_boards
        assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
        _assert_matches_fresh_schema(conn, tmp_path)


def test_v11_migration_failure_rolls_back_and_names_backup(tmp_path):
    path = tmp_path / "refract.db"
    _make_v11_db(path)
    with closing(sqlite3.connect(path)) as conn:
        # A column that already exists makes the ALTER TABLE of the migration fail.
        conn.execute("ALTER TABLE jobs ADD COLUMN session_key TEXT")
        conn.commit()
    before = digest(path)

    with pytest.raises(RuntimeError, match=r"refract\.db\.11\.bak"):
        schema.initialize(path)

    assert digest(path) == before
    assert (tmp_path / "refract.db.11.bak").exists()
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone()[0] == 11


def test_v11_checks_accept_handoff_waiting_accepted_workspace_states_and_checkpoint_source(tmp_path):
    pool = open_pool(tmp_path)
    try:
        connection = pool.connection
        seed_job(connection)
        _seed_board(connection)
        _insert_post(connection, "handoff", "j")
        for status in ("waiting", "accepted"):
            connection.execute("UPDATE phases SET status = ? WHERE board_id = 'b' AND number = 1", (status,))
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            connection.execute("UPDATE phases SET status = 'bogus' WHERE board_id = 'b' AND number = 1")
        connection.execute("UPDATE jobs SET workspace_root = '/ws/a' WHERE id = 'j'")
        assert connection.execute("SELECT workspace_root FROM jobs WHERE id = 'j'").fetchone()[0] == "/ws/a"
        connection.execute(
            "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at) "
            "VALUES ('c0', 'b', 1, 'base', 'sha', 1, 2, 't0')"
        )
        assert connection.execute("SELECT source FROM checkpoints WHERE id = 'c0'").fetchone()[0] == "checkout"
        connection.execute(
            "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at, source) "
            "VALUES ('c1', 'b', 1, 'handoff', 'sha', 1, 2, 't1', 'workspace')"
        )
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            connection.execute(
                "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at, source) "
                "VALUES ('c2', 'b', 1, 'handoff', 'sha', 1, 2, 't2', 'other')"
            )
        for state in ("creating", "ready", "failed", "removing", "removed"):
            connection.execute("DELETE FROM workspaces WHERE id = 'w1'")
            connection.execute(
                "INSERT INTO workspaces(id, board_id, phase, root, base_checkpoint, state, created_at, updated_at) "
                "VALUES ('w1', 'b', 1, '/ws/1', 'c0', ?, 't0', 't0')",
                (state,),
            )
        with pytest.raises(sqlite3.IntegrityError, match="CHECK"):
            connection.execute(
                "INSERT INTO workspaces(id, board_id, phase, root, base_checkpoint, state, created_at, updated_at) "
                "VALUES ('w2', 'b', 1, '/ws/2', 'c0', 'bogus', 't0', 't0')"
            )
        with pytest.raises(sqlite3.IntegrityError, match="UNIQUE"):
            connection.execute(
                "INSERT INTO workspaces(id, board_id, phase, root, base_checkpoint, state, created_at, updated_at) "
                "VALUES ('w2', 'b', 1, '/ws/2', 'c0', 'creating', 't0', 't0')"
            )
        connection.execute("INSERT INTO phases(board_id, number, updated_at) VALUES ('b', 2, 'now')")
        connection.execute(
            "INSERT INTO pulls(board_id, consumer_phase, producer_phase, checkpoint_id, created_at) "
            "VALUES ('b', 2, 1, 'c1', 't2')"
        )
        connection.execute("DELETE FROM boards WHERE id = 'b'")
        assert connection.execute("SELECT COUNT(*) FROM workspaces").fetchone()[0] == 0
        assert connection.execute("SELECT COUNT(*) FROM pulls").fetchone()[0] == 0
    finally:
        pool.close()
