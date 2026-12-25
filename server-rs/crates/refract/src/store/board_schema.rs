//! The board DDL of the current schema plus the frozen DDL that older migrations create.

use std::sync::LazyLock;

/// Quote each value and join them like a SQL `IN` list body.
pub(crate) fn in_list(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

// Frozen: the schema 8-10 phase statuses and schema 9-10 post kinds that older migrations create. Never edit them.
const PHASE_STATUSES_V10: [&str; 7] = [
    "todo",
    "implementing",
    "implemented",
    "reviewing",
    "done",
    "blocked",
    "requeued",
];
const POST_KINDS_V10: [&str; 9] = [
    "prompt", "note", "journal", "review", "message", "decision", "result", "question", "answer",
];
pub const BOARD_STATUSES: [&str; 3] = ["ACTIVE", "BLOCKED", "DONE"];
pub const PHASE_STATUSES: [&str; 7] = PHASE_STATUSES_V10;
pub const POST_KINDS: [&str; 9] = POST_KINDS_V10;
// Frozen: the schema 11-12 values that `schema_v11` creates. Never edit them.
const PHASE_STATUSES_V11: [&str; 9] = [
    "todo",
    "implementing",
    "implemented",
    "reviewing",
    "done",
    "blocked",
    "requeued",
    "waiting",
    "accepted",
];
const POST_KINDS_V11: [&str; 10] = [
    "prompt", "note", "journal", "review", "message", "decision", "result", "question", "answer",
    "handoff",
];
const CHECKPOINT_SOURCES_V11: [&str; 2] = ["checkout", "workspace"];
const WORKSPACE_STATES_V11: [&str; 5] = ["creating", "ready", "failed", "removing", "removed"];
pub const REVIEW_STATUSES: [&str; 3] = ["PASS", "PASS_WITH_DEBT", "FAIL"];
pub const JOB_OWNERS: [&str; 2] = ["daemon", "host"];
pub const AUTHOR_KINDS: [&str; 3] = ["coordinator", "job", "user"];
pub const JOB_BOARD_COLUMNS: [&str; 2] = ["board_id TEXT", "phase INTEGER"];
/// Frozen: the schema 11-12 column that `schema_v11` adds.
pub const JOB_WORKSPACE_ROOT_COLUMN: &str = "workspace_root TEXT";
/// `worker` or `review` for a host job, and NULL for every other job.
pub const JOB_ROLE_COLUMN: &str = "role TEXT CHECK (role IS NULL OR role IN ('worker', 'review'))";
/// The worker session key of a board phase job, resolved at admission; NULL reads as `<session>:phase:<N>`.
pub const JOB_SESSION_KEY_COLUMN: &str = "session_key TEXT";
/// The JSON list of paths that a workspace checkpoint covers; NULL for a checkpoint with no recorded scope.
pub const CHECKPOINT_PATHS_COLUMN: &str = "paths TEXT";

pub static JOB_OWNER_COLUMN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ({}))",
        in_list(&JOB_OWNERS)
    )
});
pub static CHECKPOINT_SOURCE_COLUMN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "source TEXT NOT NULL DEFAULT 'checkout' CHECK (source IN ({}))",
        in_list(&CHECKPOINT_SOURCES_V11)
    )
});
pub static PHASE_V9_COLUMNS: LazyLock<[String; 3]> = LazyLock::new(|| {
    let statuses = in_list(&REVIEW_STATUSES);
    [
        "summary TEXT".to_string(),
        format!("spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ({statuses}))"),
        format!(
            "quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ({statuses}))"
        ),
    ]
});

fn posts_ddl(kinds: &[&str]) -> String {
    let author_kinds = in_list(&AUTHOR_KINDS);
    let kinds = in_list(kinds);
    format!(
        "CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ({author_kinds})),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ({kinds})),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)"
    )
}

/// Frozen: schema 9-10 posts DDL used by `schema_v9`. Never edit it.
pub static POSTS_DDL: LazyLock<String> = LazyLock::new(|| posts_ddl(&POST_KINDS_V10));
pub static POSTS_DDL_V11: LazyLock<String> = LazyLock::new(|| posts_ddl(&POST_KINDS_V11));
pub const POSTS_INDEX_DDL: [&str; 2] = [
    "CREATE INDEX posts_board_idx ON posts(board_id, id)",
    "CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result'",
];
pub const BOARD_DEBT_DDL: [&str; 2] = [
    "CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)",
    "CREATE INDEX board_debt_board_idx ON board_debt(board_id, id)",
];

const POST_KINDS_V8: [&str; 6] = ["prompt", "note", "journal", "review", "message", "decision"];

/// Frozen: the schema 8 board DDL that `migrate_v7_to_v8` creates. Never edit it; change `BOARD_DDL` for a newer schema.
pub static BOARD_DDL_V8: LazyLock<Vec<String>> = LazyLock::new(|| {
    let board_statuses = in_list(&BOARD_STATUSES);
    let phase_statuses = in_list(&PHASE_STATUSES_V10);
    let author_kinds = in_list(&AUTHOR_KINDS);
    let post_kinds = in_list(&POST_KINDS_V8);
    vec![
        format!(
            "CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ({board_statuses})),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{{}}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
)"
        ),
        format!(
            "CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ({phase_statuses})),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (board_id, number)
)"
        ),
        format!(
            "CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ({author_kinds})),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ({post_kinds})),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)"
        ),
        "CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
)"
        .to_string(),
        "CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
)"
        .to_string(),
        "CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
)"
        .to_string(),
        "CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
)"
        .to_string(),
        "CREATE INDEX posts_board_idx ON posts(board_id, id)".to_string(),
        "CREATE INDEX mentions_target_idx ON mentions(target)".to_string(),
        "CREATE INDEX claims_path_idx ON claims(path_key)".to_string(),
        "CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at)".to_string(),
    ]
});

/// The current phases DDL.
pub static PHASES_DDL: LazyLock<String> = LazyLock::new(|| phases_ddl(&PHASE_STATUSES));
/// Frozen: the schema 11-12 phases DDL.
pub static PHASES_DDL_V11: LazyLock<String> = LazyLock::new(|| phases_ddl(&PHASE_STATUSES_V11));

fn phases_ddl(statuses: &[&str]) -> String {
    let statuses = in_list(statuses);
    let v9_columns = PHASE_V9_COLUMNS.join(",\n    ");
    format!(
        "CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ({statuses})),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    {v9_columns},
    PRIMARY KEY (board_id, number)
)"
    )
}
/// Frozen: the schema 11-12 checkpoints DDL.
pub static CHECKPOINTS_DDL: LazyLock<String> = LazyLock::new(|| {
    let source = &*CHECKPOINT_SOURCE_COLUMN;
    let paths = CHECKPOINT_PATHS_COLUMN;
    format!(
        "CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL,
    {source},
    {paths}
)"
    )
});
pub static WORKSPACES_DDL: LazyLock<String> = LazyLock::new(|| {
    let states = in_list(&WORKSPACE_STATES_V11);
    format!(
        "CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    root TEXT NOT NULL,
    base_checkpoint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ({states})),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (board_id, phase),
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)"
    )
});
pub const PULLS_DDL: &str = "CREATE TABLE pulls (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    consumer_phase INTEGER NOT NULL,
    producer_phase INTEGER NOT NULL,
    checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (board_id, consumer_phase, producer_phase),
    FOREIGN KEY (board_id, consumer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE,
    FOREIGN KEY (board_id, producer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)";

/// The current board DDL in creation order.
pub static BOARD_DDL: LazyLock<Vec<String>> = LazyLock::new(|| {
    let v8 = &*BOARD_DDL_V8;
    let mut ddl = vec![
        v8[0].clone(),
        PHASES_DDL.clone(),
        posts_ddl(&POST_KINDS),
        v8[3].clone(),
        v8[4].clone(),
        v8[5].clone(),
        v8[6].clone(),
        BOARD_DEBT_DDL[0].to_string(),
    ];
    ddl.extend(
        POSTS_INDEX_DDL
            .iter()
            .map(|statement| statement.to_string()),
    );
    ddl.extend([v8[8].clone(), v8[9].clone(), v8[10].clone()]);
    ddl.push(BOARD_DEBT_DDL[1].to_string());
    ddl
});
