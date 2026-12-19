"""Schema v8 board tables: the DDL for boards, phases, posts, mentions, reads, claims, and checkpoints."""

from __future__ import annotations


def _in(values: tuple[str, ...]) -> str:
    return ", ".join(f"'{value}'" for value in values)


BOARD_STATUSES = ("ACTIVE", "BLOCKED", "DONE")
PHASE_STATUSES = ("todo", "implementing", "implemented", "reviewing", "done", "blocked", "requeued")
POST_KINDS = ("prompt", "note", "journal", "review", "message", "decision")
AUTHOR_KINDS = ("coordinator", "job", "user")
JOB_BOARD_COLUMNS = ("board_id TEXT", "phase INTEGER")
BOARD_DDL = (
    f"""CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ({_in(BOARD_STATUSES)})),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{{}}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
)""",
    f"""CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ({_in(PHASE_STATUSES)})),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (board_id, number)
)""",
    f"""CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ({_in(AUTHOR_KINDS)})),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ({_in(POST_KINDS)})),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)""",
    """CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
)""",
    """CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
)""",
    """CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
)""",
    """CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
)""",
    "CREATE INDEX posts_board_idx ON posts(board_id, id)",
    "CREATE INDEX mentions_target_idx ON mentions(target)",
    "CREATE INDEX claims_path_idx ON claims(path_key)",
    "CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at)",
)
