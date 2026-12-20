"""Board tables: the v9 DDL for boards, phases, posts, mentions, reads, claims, checkpoints, and debt, and the frozen v8 DDL."""

from __future__ import annotations


def _in(values: tuple[str, ...]) -> str:
    return ", ".join(f"'{value}'" for value in values)


BOARD_STATUSES = ("ACTIVE", "BLOCKED", "DONE")
PHASE_STATUSES = ("todo", "implementing", "implemented", "reviewing", "done", "blocked", "requeued")
POST_KINDS = ("prompt", "note", "journal", "review", "message", "decision", "result", "question", "answer")
REVIEW_STATUSES = ("PASS", "PASS_WITH_DEBT", "FAIL")
JOB_OWNERS = ("daemon", "host")
AUTHOR_KINDS = ("coordinator", "job", "user")
JOB_BOARD_COLUMNS = ("board_id TEXT", "phase INTEGER")
JOB_OWNER_COLUMN = f"owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ({_in(JOB_OWNERS)}))"
PHASE_V9_COLUMNS = (
    "summary TEXT",
    f"spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ({_in(REVIEW_STATUSES)}))",
    f"quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ({_in(REVIEW_STATUSES)}))",
)
POSTS_DDL = f"""CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ({_in(AUTHOR_KINDS)})),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ({_in(POST_KINDS)})),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)"""
POSTS_INDEX_DDL = (
    "CREATE INDEX posts_board_idx ON posts(board_id, id)",
    "CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result'",
)
BOARD_DEBT_DDL = (
    """CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)""",
    "CREATE INDEX board_debt_board_idx ON board_debt(board_id, id)",
)
# Frozen: the schema 8 board DDL that `_migrate_v7_to_v8` creates. Never edit it; change `BOARD_DDL` for a newer schema.
_POST_KINDS_V8 = ("prompt", "note", "journal", "review", "message", "decision")
BOARD_DDL_V8 = (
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
    kind TEXT NOT NULL CHECK (kind IN ({_in(_POST_KINDS_V8)})),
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

(_BOARDS, _, _, _MENTIONS, _READS, _CLAIMS, _CHECKPOINTS, _, _MENTIONS_INDEX, _CLAIMS_INDEX, _CHECKPOINTS_INDEX) = BOARD_DDL_V8
_PHASE_V9_COLUMNS_SQL = ",\n    ".join(PHASE_V9_COLUMNS)
PHASES_DDL = f"""CREATE TABLE phases (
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
    {_PHASE_V9_COLUMNS_SQL},
    PRIMARY KEY (board_id, number)
)"""
BOARD_DDL = (
    _BOARDS, PHASES_DDL, POSTS_DDL, _MENTIONS, _READS, _CLAIMS, _CHECKPOINTS, BOARD_DEBT_DDL[0],
    *POSTS_INDEX_DDL, _MENTIONS_INDEX, _CLAIMS_INDEX, _CHECKPOINTS_INDEX, BOARD_DEBT_DDL[1],
)
