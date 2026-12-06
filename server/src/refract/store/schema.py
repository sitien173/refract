"""Schema v3: one DDL, `open` for a fresh file, v1->v2->v3 migration, and `.bak` retire for others."""

from __future__ import annotations

import json
import logging
import os
import shutil
import sqlite3
import tempfile
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path
from typing import get_args

from refract.models import FAILURE_KINDS, LEGACY_AGENT_NAMES, JobState

log = logging.getLogger("refract.database")
SCHEMA_VERSION = 3
ATTEMPT_REASONS = ("initial", "retry", "fresh_session", "fallback")
QUESTION_STATES = ("open", "answered", "expired")
CARD_STATES = ("todo", "in_progress", "in_review", "done", "cancelled", "archived")
SIDECARS = ("", "-wal", "-shm")


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def _in(values: tuple[str, ...]) -> str:
    return ", ".join(f"'{value}'" for value in values)


_STATES = _in(get_args(JobState))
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
    updated_at TEXT NOT NULL
);
CREATE TABLE attempts (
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
    UNIQUE (job_id, seq)
);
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
CREATE TABLE cards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL CHECK (state IN ({_in(CARD_STATES)})),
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
    from_state TEXT CHECK (from_state IS NULL OR from_state IN ({_in(CARD_STATES)})),
    to_state TEXT NOT NULL CHECK (to_state IN ({_in(CARD_STATES)})),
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
PRAGMA user_version={SCHEMA_VERSION};
COMMIT;
"""


def initialize(path: Path) -> None:
    """Make `path` a schema v3 database; migrate v1 and v2 in place or retire any other user_version."""
    path.parent.mkdir(parents=True, exist_ok=True)
    version = _probe_version(path)
    if version == SCHEMA_VERSION:
        return
    if version == 1:
        _migrate_v1_to_v2(path)
        version = 2
    if version == 2:
        _migrate_v2_to_v3(path)
        return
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


def _probe_version(path: Path) -> int | None:
    """Read user_version from a scratch copy so the database bytes stay untouched; None when missing or empty."""
    if not path.exists() or path.stat().st_size == 0:
        return None
    for attempt in range(3):
        try:
            return _probe_scratch_copy(path)
        except FileNotFoundError:
            # A closing writer checkpointed the -wal into the main file and deleted it; recopy.
            if attempt == 2:
                raise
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


def _map_legacy_agent_names(connection: sqlite3.Connection, table: str) -> None:
    for old_name, new_name in LEGACY_AGENT_NAMES.items():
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
        data["agent"] = LEGACY_AGENT_NAMES.get(legacy, legacy)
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
    """Back up a v2 database to `<name>.2.bak*` and rebuild the card tables so their CHECKs accept `archived`."""
    backup, _ = _backup_files(path, 2)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            # SQLite cannot alter a CHECK, so each table is rebuilt from the DDL; foreign keys stay off while it is dropped.
            connection.execute("PRAGMA foreign_keys=OFF")
            connection.execute("BEGIN IMMEDIATE")
            for table in ("cards", "card_moves"):
                start = DDL.index(f"CREATE TABLE {table} (")
                create = DDL[start:DDL.index(");", start) + 2]
                connection.execute(create.replace(f"CREATE TABLE {table} (", f"CREATE TABLE {table}_v3 (", 1))
                columns = ", ".join(row[1] for row in connection.execute(f"PRAGMA table_info({table})"))
                connection.execute(f"INSERT INTO {table}_v3 ({columns}) SELECT {columns} FROM {table}")
                connection.execute(f"DROP TABLE {table}")
                connection.execute(f"ALTER TABLE {table}_v3 RENAME TO {table}")
                for line in DDL.splitlines():
                    if line.startswith("CREATE INDEX") and f" ON {table}(" in line:
                        connection.execute(line)
            connection.execute(f"PRAGMA user_version = {SCHEMA_VERSION}")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v2 to v3 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 2 to %s (backup at %s)", SCHEMA_VERSION, backup,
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
