"""Schema v11 migration: workspaces, pulls, jobs.workspace_root, checkpoints.source and paths, and new post/phase checks."""

from __future__ import annotations

import logging
import sqlite3
from contextlib import closing
from pathlib import Path

from refract.store.board_schema import (
    CHECKPOINT_PATHS_COLUMN,
    CHECKPOINT_SOURCE_COLUMN,
    JOB_WORKSPACE_ROOT_COLUMN,
    PHASES_DDL,
    POSTS_DDL_V11,
    POSTS_INDEX_DDL,
    PULLS_DDL,
    WORKSPACES_DDL,
)
from refract.store.schema_support import backup_files

log = logging.getLogger("refract.database")
_PHASE_COLUMNS = (
    "board_id, number, title, status, files_json, depends_json, base_checkpoint, impl_checkpoint, "
    "impl_job, review_job, updated_at, summary, spec_status, quality_status"
)
_POST_COLUMNS = "id, board_id, phase, author_kind, author_job_id, kind, body, created_at"


class _MigrationCheckError(ValueError):
    """A database check that blocks the v11 migration."""


def migrate_v10_to_v11(path: Path) -> None:
    """Back up a v10 database to `<name>.10.bak*` and migrate it to v11 in one transaction.

    `phases` and `posts` are rebuilt through temporary tables so their CHECK constraints accept `waiting`, `accepted`,
    and `handoff`. Neither table is renamed, because a rename rewrites foreign key text in `mentions` and `board_debt`.
    Foreign keys stay off for the transaction so the drops delete no child rows, and `foreign_key_check` runs before the
    commit.
    """
    backup, _ = backup_files(path, 10)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("PRAGMA foreign_keys = OFF")
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(f"ALTER TABLE jobs ADD COLUMN {JOB_WORKSPACE_ROOT_COLUMN}")
            connection.execute(f"ALTER TABLE checkpoints ADD COLUMN {CHECKPOINT_SOURCE_COLUMN}")
            connection.execute(f"ALTER TABLE checkpoints ADD COLUMN {CHECKPOINT_PATHS_COLUMN}")
            connection.execute(f"CREATE TEMP TABLE phases_v10 AS SELECT {_PHASE_COLUMNS} FROM phases")
            connection.execute("DROP TABLE phases")
            connection.execute(PHASES_DDL)
            connection.execute(
                f"INSERT INTO phases({_PHASE_COLUMNS}) SELECT {_PHASE_COLUMNS} FROM phases_v10 ORDER BY board_id, number"
            )
            connection.execute("DROP TABLE phases_v10")
            connection.execute(f"CREATE TEMP TABLE posts_v10 AS SELECT {_POST_COLUMNS} FROM posts")
            connection.execute("DROP TABLE posts")
            connection.execute(POSTS_DDL_V11)
            connection.execute(
                f"INSERT INTO posts({_POST_COLUMNS}) SELECT {_POST_COLUMNS} FROM posts_v10 ORDER BY id"
            )
            connection.execute("DROP TABLE posts_v10")
            for statement in (*POSTS_INDEX_DDL, WORKSPACES_DDL, PULLS_DDL):
                connection.execute(statement)
            if violations := connection.execute("PRAGMA foreign_key_check").fetchall():
                raise _MigrationCheckError(f"Foreign key check failed for {len(violations)} rows.")
            connection.execute("PRAGMA user_version = 11")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            reason = f": {exc}" if isinstance(exc, _MigrationCheckError) else ""
            raise RuntimeError(
                f"Database migration from v10 to v11 failed; backup at {backup}{reason}"
            ) from exc
    log.info(
        "Migrated database from schema 10 to 11 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )
