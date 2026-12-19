"""Schema v8: one DDL, `open` for a fresh file, v1-v7 migrations, and `.bak` retire for others."""

from __future__ import annotations

import json
import logging
import os
import shutil
import sqlite3
import tempfile
import time
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path
from typing import get_args

from refract.models import FAILURE_KINDS, JobState
from refract.store.board_schema import BOARD_DDL, JOB_BOARD_COLUMNS

log = logging.getLogger("refract.database")
SCHEMA_VERSION = 8
ATTEMPT_REASONS = ("initial", "retry", "fresh_session", "fallback", "resume")
QUESTION_STATES = ("open", "answered", "expired")
SIDECARS = ("", "-wal", "-shm")
_PROBE_RETRY_DELAY_S = 0.05


def utc_now() -> str:
    return datetime.now(UTC).isoformat()


def _in(values: tuple[str, ...]) -> str:
    return ", ".join(f"'{value}'" for value in values)


_STATES = _in(get_args(JobState))
_STATS_INDEX_DDL = (
    "CREATE INDEX IF NOT EXISTS jobs_state_finished_idx "
    "ON jobs(state, COALESCE(finished_at, updated_at))"
)
_ATTEMPTS_V5_DDL = f"""CREATE TABLE attempts (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    reason TEXT NOT NULL CHECK (reason IN ({_in(ATTEMPT_REASONS)})),
    target TEXT NOT NULL,
    backend TEXT NOT NULL DEFAULT '',
    model TEXT,
    state TEXT NOT NULL CHECK (state IN ({_STATES})),
    failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({_in(FAILURE_KINDS)})),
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
    reasoning TEXT NOT NULL DEFAULT '',
    UNIQUE (job_id, seq)
)"""
_NEW_SESSION_COLUMN = "new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1))"
_ATTEMPTS_DDL = _ATTEMPTS_V5_DDL.replace(
    "    UNIQUE (job_id, seq)", f"    {_NEW_SESSION_COLUMN},\n    UNIQUE (job_id, seq)"
)
_ATTEMPTS_INDEX_DDL = "CREATE INDEX attempts_job_idx ON attempts(job_id, seq)"

DDL = f"""
BEGIN;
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
    state TEXT NOT NULL CHECK (state IN ({_STATES})),
    failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ({_in(FAILURE_KINDS)})),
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
    updated_at TEXT NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    board_id TEXT,
    phase INTEGER
);
{_ATTEMPTS_DDL};
CREATE TABLE questions (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
    text TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ({_in(QUESTION_STATES)})),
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
{_STATS_INDEX_DDL};
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
{_ATTEMPTS_INDEX_DDL};
CREATE INDEX questions_job_idx ON questions(job_id, state);
{";\n".join(BOARD_DDL)};
PRAGMA user_version={SCHEMA_VERSION};
COMMIT;
"""
_ATTEMPT_COLUMNS = (
    "id, job_id, seq, reason, target, backend, model, state, failure_kind, replay_safe, started_at, finished_at, "
    "duration_ms, tok_context_used, tok_context_window, tok_input, tok_output, tok_cache_read, tok_cache_write, "
    "steps, reasoning"
)


def initialize(path: Path) -> None:
    """Make `path` a schema v8 database; migrate v1-v7 in place or retire any other user_version."""
    path.parent.mkdir(parents=True, exist_ok=True)
    version = _probe_version(path)
    migrations = (
        _migrate_v1_to_v2, _migrate_v2_to_v3, _migrate_v3_to_v4, _migrate_v4_to_v5,
        _migrate_v5_to_v6, _migrate_v6_to_v7, _migrate_v7_to_v8,
    )
    if version is not None and 1 <= version < SCHEMA_VERSION:
        for migrate in migrations[version - 1:]:
            migrate(path)
    elif version != SCHEMA_VERSION:
        if version is not None:
            _retire(path, version)
        with closing(sqlite3.connect(path, isolation_level=None)) as connection:
            connection.execute("PRAGMA journal_mode=WAL")
            try:
                connection.executescript(DDL)
            except BaseException:
                if connection.in_transaction:
                    connection.execute("ROLLBACK")
                raise
    _ensure_indexes(path)


def _ensure_indexes(path: Path) -> None:
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        connection.execute(_STATS_INDEX_DDL)


def _probe_version(path: Path) -> int | None:
    """Read user_version from a scratch copy so the database bytes stay untouched; None when missing or empty."""
    if not path.exists() or path.stat().st_size == 0:
        return None
    for attempt in range(3):
        try:
            return _probe_scratch_copy(path)
        except (FileNotFoundError, PermissionError):
            # A closing writer checkpointed the -wal into the main file and deleted it (FileNotFoundError), or
            # Windows reports a -wal pending deletion as PermissionError; wait briefly and recopy.
            if attempt == 2:
                raise
            time.sleep(_PROBE_RETRY_DELAY_S)
    raise AssertionError("unreachable")


def _probe_scratch_copy(path: Path) -> int:
    with tempfile.TemporaryDirectory(prefix=".version-probe-", dir=path.parent) as scratch:
        copy = Path(scratch) / "probe.db"
        shutil.copyfile(path, copy)
        wal = Path(f"{path}-wal")
        if wal.exists():
            shutil.copyfile(wal, Path(f"{copy}-wal"))
        with closing(sqlite3.connect(f"{copy.as_uri()}?mode=ro", uri=True)) as probe:
            return int(probe.execute("PRAGMA user_version").fetchone()[0])


def _backup_files(path: Path, version: int) -> tuple[str, list[str]]:
    """Copy the database and its -wal and -shm to `<name>.<version>.bak*` using exclusive create.

    Every name in SIDECARS is claimed for the backup with mode "xb", an empty file standing in for an absent source
    sidecar. Any existing entry, even a dangling symlink, fails with FileExistsError; the copies this attempt made are
    removed and the whole set retries under the next counter. No existing file is overwritten.
    """
    present = [suffix for suffix in SIDECARS if os.path.lexists(f"{path}{suffix}")]
    counter = 0
    while True:
        backup = f"{path}.{version}.bak" + (f".{counter}" if counter else "")
        counter += 1
        created: list[str] = []
        try:
            for suffix in SIDECARS:
                _copy_exclusive(f"{path}{suffix}" if suffix in present else None, f"{backup}{suffix}", created)
        except BaseException as exc:
            for name in created:
                os.unlink(name)
            if isinstance(exc, FileExistsError):
                continue
            raise
        break
    _fsync_directory(path.parent)
    return backup, present


def _retire(path: Path, version: int) -> None:
    """Back up the database and its -wal and -shm to `<name>.<version>.bak*`, then unlink the originals."""
    backup, present = _backup_files(path, version)
    # A crash between unlinks leaves the main file beside a complete durable backup; a later backup of it loses nothing.
    for suffix in reversed(present):
        os.unlink(f"{path}{suffix}")
    log.warning(
        "Backed up database with schema %s to %s and replaced it with a new database", version, backup,
        extra={"event": "database.retired", "database": path.as_posix(), "schema_version": version, "backup": backup},
    )


_LEGACY_AGENT_NAMES = {"implement": "impl", "consult": "advise", "other": "general"}


def _map_legacy_agent_names(connection: sqlite3.Connection, table: str) -> None:
    for old_name, new_name in _LEGACY_AGENT_NAMES.items():
        connection.execute(
            f"UPDATE {table} SET agent = ? WHERE agent = ?",
            (new_name, old_name),
        )


def _rewrite_plan_json(connection: sqlite3.Connection) -> None:
    rows = connection.execute("SELECT id, plan_json FROM jobs").fetchall()
    for job_id, raw_plan in rows:
        try:
            data = json.loads(raw_plan)
        except (TypeError, json.JSONDecodeError):
            continue
        if not isinstance(data, dict) or "workflow" not in data:
            continue
        legacy = str(data.pop("workflow"))
        data["agent"] = _LEGACY_AGENT_NAMES.get(legacy, legacy)
        connection.execute(
            "UPDATE jobs SET plan_json = ? WHERE id = ?",
            (json.dumps(data), job_id),
        )


def _migrate_v1_to_v2(path: Path) -> None:
    """Back up a v1 database to `<name>.1.bak*` and migrate it to v2 in one transaction."""
    backup, _ = _backup_files(path, 1)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute("ALTER TABLE jobs RENAME COLUMN workflow TO agent")
            connection.execute("ALTER TABLE session_routes RENAME COLUMN workflow TO agent")
            connection.execute("ALTER TABLE backend_sessions RENAME COLUMN workflow TO agent")
            _map_legacy_agent_names(connection, "jobs")
            _map_legacy_agent_names(connection, "session_routes")
            _map_legacy_agent_names(connection, "backend_sessions")
            _rewrite_plan_json(connection)
            connection.execute("PRAGMA user_version = 2")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v1 to v2 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 1 to 2 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v2_to_v3(path: Path) -> None:
    """Back up a v2 database to `<name>.2.bak*` and migrate it to v3 in one transaction."""
    backup, _ = _backup_files(path, 2)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute("DROP TABLE IF EXISTS card_moves")
            connection.execute("DROP TABLE IF EXISTS card_jobs")
            connection.execute("DROP TABLE IF EXISTS cards")
            connection.execute("ALTER TABLE attempts ADD COLUMN steps TEXT")
            connection.execute("PRAGMA user_version = 3")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v2 to v3 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 2 to 3 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v3_to_v4(path: Path) -> None:
    """Back up a v3 database to `<name>.3.bak*` and migrate it to v4 in one transaction."""
    backup, _ = _backup_files(path, 3)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute("ALTER TABLE attempts ADD COLUMN reasoning TEXT NOT NULL DEFAULT ''")
            connection.execute("PRAGMA user_version = 4")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v3 to v4 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 3 to 4 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v4_to_v5(path: Path) -> None:
    """Back up a v4 database to `<name>.4.bak*` and rebuild `attempts` so its reason CHECK accepts `resume`.

    SQLite cannot alter a CHECK, so the rows move through a temporary table. The table is not renamed, because a
    rename rewrites the `questions.attempt_id` foreign key text. Foreign keys stay off for the transaction so the drop
    does not null the links.
    """
    backup, _ = _backup_files(path, 4)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("PRAGMA foreign_keys = OFF")
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(f"CREATE TEMP TABLE attempts_v4 AS SELECT {_ATTEMPT_COLUMNS} FROM attempts")
            connection.execute("DROP TABLE attempts")
            connection.execute(_ATTEMPTS_V5_DDL)
            connection.execute(
                f"INSERT INTO attempts({_ATTEMPT_COLUMNS}) SELECT {_ATTEMPT_COLUMNS} FROM attempts_v4"
            )
            connection.execute("DROP TABLE attempts_v4")
            connection.execute(_ATTEMPTS_INDEX_DDL)
            connection.execute("PRAGMA user_version = 5")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v4 to v5 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 4 to 5 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v5_to_v6(path: Path) -> None:
    """Back up a v5 database to `<name>.5.bak*` and migrate it to v6 in one transaction."""
    backup, _ = _backup_files(path, 5)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(
                "ALTER TABLE jobs ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))"
            )
            connection.execute("PRAGMA user_version = 6")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v5 to v6 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 5 to 6 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v6_to_v7(path: Path) -> None:
    """Back up a v6 database to `<name>.6.bak*` and migrate it to v7 in one transaction."""
    backup, _ = _backup_files(path, 6)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(f"ALTER TABLE attempts ADD COLUMN {_NEW_SESSION_COLUMN}")
            connection.execute("PRAGMA user_version = 7")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v6 to v7 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 6 to 7 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _migrate_v7_to_v8(path: Path) -> None:
    """Back up a v7 database to `<name>.7.bak*` and add the board tables and job columns in one transaction."""
    backup, _ = _backup_files(path, 7)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            for column in JOB_BOARD_COLUMNS:
                connection.execute(f"ALTER TABLE jobs ADD COLUMN {column}")
            for statement in BOARD_DDL:
                connection.execute(statement)
            connection.execute("PRAGMA user_version = 8")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v7 to v8 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 7 to 8 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )


def _fsync_directory(directory: Path) -> None:
    if os.name == "nt":  # Windows cannot open a directory for fsync; NTFS journals metadata.
        return
    fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _copy_exclusive(src: str | None, dst: str, created: list[str]) -> None:
    if os.path.lexists(dst):  # On Windows, "xb" follows a dangling symlink and creates its target.
        raise FileExistsError(dst)
    with open(dst, "xb") as out:
        created.append(dst)
        if src is not None:
            with open(src, "rb") as source:
                shutil.copyfileobj(source, out)
        out.flush()
        os.fsync(out.fileno())
