"""Schema v12 migration: the nullable column jobs.session_key."""

from __future__ import annotations

import logging
import sqlite3
from contextlib import closing
from pathlib import Path

from refract.store.board_schema import JOB_SESSION_KEY_COLUMN
from refract.store.schema_support import backup_files

log = logging.getLogger("refract.database")


def migrate_v11_to_v12(path: Path) -> None:
    """Back up a v11 database to `<name>.11.bak*` and add `jobs.session_key` in one transaction.

    Existing jobs keep a NULL key, which reads as `<session>:phase:<N>`, so they run as they did before.
    """
    backup, _ = backup_files(path, 11)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(f"ALTER TABLE jobs ADD COLUMN {JOB_SESSION_KEY_COLUMN}")
            connection.execute("PRAGMA user_version = 12")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            raise RuntimeError(
                f"Database migration from v11 to v12 failed; backup at {backup}"
            ) from exc
    log.info(
        "Migrated database from schema 11 to 12 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )
