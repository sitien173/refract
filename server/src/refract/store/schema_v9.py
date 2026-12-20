"""Schema v9 migration: board debt and phase summaries become rows, and posts gain the new kinds."""

from __future__ import annotations

import json
import logging
import sqlite3
from contextlib import closing
from pathlib import Path

from refract.store.board_schema import (
    BOARD_DEBT_DDL,
    JOB_OWNER_COLUMN,
    PHASE_V9_COLUMNS,
    POSTS_DDL,
    POSTS_INDEX_DDL,
)
from refract.store.schema_support import backup_files, utc_now

log = logging.getLogger("refract.database")
_POST_COLUMNS = "id, board_id, phase, author_kind, author_job_id, kind, body, created_at"


class _BadBoardState(ValueError):
    """A v8 board state or database check that blocks the v9 migration."""


def _board_state_rows(connection: sqlite3.Connection) -> list[tuple[str, dict, list[tuple[int, str, str]], list[tuple[int, str]]]]:
    """Read each board's state, and return its new state with its debt rows and phase summaries; raise _BadBoardState on a bad entry."""
    boards = []
    for board_id, raw in connection.execute("SELECT id, state_json FROM boards ORDER BY id").fetchall():
        state = json.loads(raw)
        if not isinstance(state, dict):
            raise _BadBoardState(f"Board {board_id} has a state that is not an object.")
        if "debt" not in state and "completed_phases" not in state:
            continue
        numbers = {row[0] for row in connection.execute("SELECT number FROM phases WHERE board_id = ?", (board_id,))}
        debt = [
            (phase, values[0], values[1])
            for phase, values in _state_entries(board_id, state, "debt", ("item", "owner"), numbers)
        ]
        summaries = [(phase, values[0]) for phase, values in _state_entries(board_id, state, "completed_phases", ("summary",), numbers)]
        boards.append((board_id, state, debt, summaries))
    return boards


def _state_entries(
    board_id: str, state: dict, key: str, fields: tuple[str, ...], numbers: set[int],
) -> list[tuple[int, list[str]]]:
    """Remove `key` from `state` and return its entries as (phase, field values); raise _BadBoardState on a bad entry."""
    entries = state.pop(key, [])
    if not isinstance(entries, list):
        raise _BadBoardState(f"Board {board_id} state {key!r} is not a list.")
    rows = []
    for entry in entries:
        entry = entry if isinstance(entry, dict) else {}
        phase = entry.get("phase")
        if type(phase) is not int or phase not in numbers:
            raise _BadBoardState(f"Board {board_id} state {key!r} has an entry with an unknown phase: {phase!r}.")
        values = [value for value in (entry.get(field) for field in fields) if isinstance(value, str)]
        if len(values) != len(fields) or (key == "debt" and not all(value.strip() for value in values)):
            raise _BadBoardState(f"Board {board_id} state {key!r} has an entry for phase {phase} without {' and '.join(fields)} text.")
        rows.append((phase, values))
    return rows


def migrate_v8_to_v9(path: Path) -> None:
    """Back up a v8 database to `<name>.8.bak*` and migrate it to v9 in one transaction.

    The job owner and phase columns are added in place. `posts` is rebuilt through a temporary table for the new kinds
    and the one-result index. The table is not renamed, because a rename rewrites the `mentions.post_id` foreign key
    text. Foreign keys stay off for the transaction so the drop deletes no mentions, and `foreign_key_check` runs before
    the commit. State `debt` and `completed_phases` become rows, and the keys leave the state only after every row is in.
    """
    backup, _ = backup_files(path, 8)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        try:
            connection.execute("PRAGMA foreign_keys = OFF")
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(f"ALTER TABLE jobs ADD COLUMN {JOB_OWNER_COLUMN}")
            for column in PHASE_V9_COLUMNS:
                connection.execute(f"ALTER TABLE phases ADD COLUMN {column}")
            connection.execute(f"CREATE TEMP TABLE posts_v8 AS SELECT {_POST_COLUMNS} FROM posts")
            connection.execute("DROP TABLE posts")
            connection.execute(POSTS_DDL)
            connection.execute(f"INSERT INTO posts({_POST_COLUMNS}) SELECT {_POST_COLUMNS} FROM posts_v8 ORDER BY id")
            connection.execute("DROP TABLE posts_v8")
            for statement in (*POSTS_INDEX_DDL, *BOARD_DEBT_DDL):
                connection.execute(statement)
            boards = _board_state_rows(connection)
            now = utc_now()
            for board_id, _, debt, summaries in boards:
                connection.executemany(
                    "INSERT INTO board_debt(board_id, phase, item, owner, created_at) VALUES (?, ?, ?, ?, ?)",
                    [(board_id, phase, item, owner, now) for phase, item, owner in debt],
                )
                connection.executemany(
                    "UPDATE phases SET summary = ? WHERE board_id = ? AND number = ?",
                    [(summary, board_id, phase) for phase, summary in summaries],
                )
            for board_id, state, _, _ in boards:
                connection.execute("UPDATE boards SET state_json = ? WHERE id = ?", (json.dumps(state), board_id))
            if violations := connection.execute("PRAGMA foreign_key_check").fetchall():
                raise _BadBoardState(f"Foreign key check failed for {len(violations)} rows.")
            connection.execute("PRAGMA user_version = 9")
            connection.execute("COMMIT")
        except BaseException as exc:
            if connection.in_transaction:
                connection.execute("ROLLBACK")
            reason = f": {exc}" if isinstance(exc, _BadBoardState) else ""
            raise RuntimeError(
                f"Database migration from v8 to v9 failed; backup at {backup}{reason}"
            ) from exc
    log.info(
        "Migrated database from schema 8 to 9 (backup at %s)", backup,
        extra={"event": "database.migrated", "database": path.as_posix(), "backup": backup},
    )
