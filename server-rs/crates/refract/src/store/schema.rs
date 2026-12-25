//! Port of `server/src/refract/store/schema.py`: schema v12 with one DDL, `initialize` for a fresh file, the v1 to v11 migrations, and `.bak` retire for other versions.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::StoreError;
use super::board_schema::{
    BOARD_DDL, BOARD_DDL_V8, JOB_BOARD_COLUMNS, JOB_OWNER_COLUMN, JOB_SESSION_KEY_COLUMN,
    JOB_WORKSPACE_ROOT_COLUMN, in_list,
};
use super::schema_support::{backup_files, python_json_dumps, python_repr};
use super::schema_v9::migrate_v8_to_v9;
use super::schema_v11::migrate_v10_to_v11;
use super::schema_v12::migrate_v11_to_v12;
use crate::models::{FAILURE_KINDS, JobState};

pub use super::schema_support::{SIDECARS, utc_now};

/// The schema version that this store writes. The Rust store never writes a higher one.
pub const SCHEMA_VERSION: i64 = 12;
pub const ATTEMPT_REASONS: [&str; 5] = ["initial", "retry", "fresh_session", "fallback", "resume"];
pub const QUESTION_STATES: [&str; 3] = ["open", "answered", "expired"];
const PROBE_RETRY_DELAY: Duration = Duration::from_millis(50);

fn states() -> String {
    let names: Vec<&str> = JobState::ALL.iter().map(|state| state.as_str()).collect();
    in_list(&names)
}

const STATS_INDEX_DDL: &str = "CREATE INDEX IF NOT EXISTS jobs_state_finished_idx \
ON jobs(state, COALESCE(finished_at, updated_at))";
const NEW_SESSION_COLUMN: &str =
    "new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1))";
/// The worker CLI session the attempt used; NULL when the CLI reported none or the attempt predates schema 10.
const BACKEND_SESSION_COLUMN: &str = "backend_session_id TEXT";
const ATTEMPTS_INDEX_DDL: &str = "CREATE INDEX attempts_job_idx ON attempts(job_id, seq)";

static ATTEMPTS_V5_DDL: LazyLock<String> = LazyLock::new(|| {
    let states = states();
    let failure_kinds = in_list(&FAILURE_KINDS);
    let reasons = in_list(&ATTEMPT_REASONS);
    format!(
        "CREATE TABLE attempts (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    reason TEXT NOT NULL CHECK (reason IN ({reasons})),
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
    reasoning TEXT NOT NULL DEFAULT '',
    UNIQUE (job_id, seq)
)"
    )
});

static ATTEMPTS_DDL: LazyLock<String> = LazyLock::new(|| {
    ATTEMPTS_V5_DDL.replace(
        "    UNIQUE (job_id, seq)",
        &format!(
            "    {NEW_SESSION_COLUMN},\n    {BACKEND_SESSION_COLUMN},\n    UNIQUE (job_id, seq)"
        ),
    )
});

/// The schema v12 DDL for a fresh database, in one transaction that ends with the user version.
pub static DDL: LazyLock<String> = LazyLock::new(|| {
    let states = states();
    let failure_kinds = in_list(&FAILURE_KINDS);
    let question_states = in_list(&QUESTION_STATES);
    let owner = &*JOB_OWNER_COLUMN;
    let workspace_root = JOB_WORKSPACE_ROOT_COLUMN;
    let session_key = JOB_SESSION_KEY_COLUMN;
    let attempts = &*ATTEMPTS_DDL;
    let board = BOARD_DDL.join(";\n");
    format!(
        "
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
    updated_at TEXT NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)),
    board_id TEXT,
    phase INTEGER,
    {owner},
    {workspace_root},
    {session_key}
);
{attempts};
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
{STATS_INDEX_DDL};
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
{ATTEMPTS_INDEX_DDL};
CREATE INDEX questions_job_idx ON questions(job_id, state);
{board};
PRAGMA user_version={SCHEMA_VERSION};
COMMIT;
"
    )
});

const ATTEMPT_COLUMNS: &str = "id, job_id, seq, reason, target, backend, model, state, failure_kind, replay_safe, started_at, finished_at, \
duration_ms, tok_context_used, tok_context_window, tok_input, tok_output, tok_cache_read, tok_cache_write, \
steps, reasoning";

type Migration = fn(&Path) -> Result<(), StoreError>;

/// Make `path` a schema v12 database. Migrate v1 to v11 in place, or retire any other user version.
pub fn initialize(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let version = probe_version(path)?;
    let migrations: [Migration; 11] = [
        migrate_v1_to_v2,
        migrate_v2_to_v3,
        migrate_v3_to_v4,
        migrate_v4_to_v5,
        migrate_v5_to_v6,
        migrate_v6_to_v7,
        migrate_v7_to_v8,
        migrate_v8_to_v9,
        migrate_v9_to_v10,
        migrate_v10_to_v11,
        migrate_v11_to_v12,
    ];
    match version {
        Some(version) if (1..SCHEMA_VERSION).contains(&version) => {
            for migrate in &migrations[(version - 1) as usize..] {
                migrate(path)?;
            }
        }
        Some(SCHEMA_VERSION) => {}
        other => {
            if let Some(version) = other {
                retire(path, version)?;
            }
            create_fresh(path, &DDL)?;
        }
    }
    ensure_indexes(path)
}

/// Create the tables in one transaction. A failure rolls back, so no half-built database remains.
fn create_fresh(path: &Path, ddl: &str) -> Result<(), StoreError> {
    let connection = Connection::open(path)?;
    connection.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    if let Err(error) = connection.execute_batch(ddl) {
        if !connection.is_autocommit() {
            let _ = connection.execute_batch("ROLLBACK");
        }
        return Err(error.into());
    }
    Ok(())
}

fn ensure_indexes(path: &Path) -> Result<(), StoreError> {
    let connection = open_raw(path)?;
    connection.execute_batch(STATS_INDEX_DDL)?;
    Ok(())
}

/// Open a plain connection for a one-off schema step. Foreign keys stay off, as in a default Python connection.
fn open_raw(path: &Path) -> Result<Connection, StoreError> {
    let connection = Connection::open(path)?;
    connection.execute_batch("PRAGMA foreign_keys = OFF")?;
    Ok(connection)
}

/// Read user_version from a scratch copy so the database bytes stay untouched. None when the file is missing or empty.
fn probe_version(path: &Path) -> Result<Option<i64>, StoreError> {
    probe_version_with(path, &probe_scratch_copy)
}

fn probe_version_with(
    path: &Path,
    probe: &dyn Fn(&Path) -> Result<i64, StoreError>,
) -> Result<Option<i64>, StoreError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.len() > 0 => {}
        _ => return Ok(None),
    }
    for attempt in 0..3 {
        match probe(path) {
            Ok(version) => return Ok(Some(version)),
            // A closing writer checkpointed the -wal into the main file and deleted it (NotFound), or Windows
            // reports a -wal pending deletion as PermissionDenied. Wait briefly and copy again.
            Err(StoreError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                if attempt == 2 {
                    return Err(StoreError::Io(error));
                }
                thread::sleep(PROBE_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the third attempt returns")
}

fn probe_scratch_copy(path: &Path) -> Result<i64, StoreError> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let scratch = tempfile::Builder::new()
        .prefix(".version-probe-")
        .tempdir_in(parent)?;
    let copy = scratch.path().join("probe.db");
    fs::copy(path, &copy)?;
    let wal = format!("{}-wal", path.display());
    if Path::new(&wal).exists() {
        fs::copy(&wal, format!("{}-wal", copy.display()))?;
    }
    let probe = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: i64 = probe.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    drop(probe);
    Ok(version)
}

/// Back up the database and its -wal and -shm to `<name>.<version>.bak*`, then unlink the originals.
fn retire(path: &Path, version: i64) -> Result<(), StoreError> {
    let (backup, present) = backup_files(path, version)?;
    // A crash between unlinks leaves the main file beside a complete durable backup. A later backup of it loses nothing.
    for suffix in present.iter().rev() {
        fs::remove_file(format!("{}{suffix}", path.display()))?;
    }
    tracing::warn!(
        event = "database.retired",
        database = %posix(path),
        schema_version = version,
        backup = %backup,
        "Backed up database with schema {version} to {backup} and replaced it with a new database"
    );
    Ok(())
}

pub(crate) fn posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A step of a migration failed.
pub(crate) enum StepError {
    Sql(rusqlite::Error),
    /// Any other failure. The migration error names the backup but gives no reason, like Python.
    Other(Box<dyn std::error::Error + Send + Sync>),
    /// A database or board state check that blocks the migration. The message joins the failure text.
    Check(String),
}

impl From<rusqlite::Error> for StepError {
    fn from(error: rusqlite::Error) -> Self {
        StepError::Sql(error)
    }
}

/// Back up a database at version `from` to `<name>.<from>.bak*`, run `body` and the version bump in one transaction.
///
/// A failure rolls the transaction back and names the backup in the error.
pub(crate) fn migrate_in_place(
    path: &Path,
    from: i64,
    body: impl FnOnce(&Connection) -> Result<(), StepError>,
) -> Result<(), StoreError> {
    let to = from + 1;
    let (backup, _) = backup_files(path, from)?;
    let connection = open_raw(path)?;
    let outcome = (|| -> Result<(), StepError> {
        connection.execute_batch("BEGIN IMMEDIATE")?;
        body(&connection)?;
        connection.execute_batch(&format!("PRAGMA user_version = {to}"))?;
        connection.execute_batch("COMMIT")?;
        Ok(())
    })();
    if let Err(step) = outcome {
        if !connection.is_autocommit() {
            let _ = connection.execute_batch("ROLLBACK");
        }
        let (reason, source) = match step {
            StepError::Check(text) => (format!(": {text}"), None),
            StepError::Sql(error) => (
                String::new(),
                Some(Box::new(error) as Box<dyn std::error::Error + Send + Sync>),
            ),
            StepError::Other(error) => (String::new(), Some(error)),
        };
        return Err(StoreError::Migration {
            message: format!(
                "Database migration from v{from} to v{to} failed; backup at {backup}{reason}"
            ),
            source,
        });
    }
    drop(connection);
    tracing::info!(
        event = "database.migrated",
        database = %posix(path),
        backup = %backup,
        "Migrated database from schema {from} to {to} (backup at {backup})"
    );
    Ok(())
}

/// The legacy agent names that schema 2 replaced.
const LEGACY_AGENT_NAMES: [(&str, &str); 3] = [
    ("implement", "worker"),
    ("consult", "advise"),
    ("other", "general"),
];

fn legacy_agent_name(name: &str) -> &str {
    LEGACY_AGENT_NAMES
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, new)| new)
}

fn map_legacy_agent_names(connection: &Connection, table: &str) -> Result<(), StepError> {
    for (old_name, new_name) in LEGACY_AGENT_NAMES {
        connection.execute(
            &format!("UPDATE {table} SET agent = ?1 WHERE agent = ?2"),
            [new_name, old_name],
        )?;
    }
    Ok(())
}

/// Python `str()` of a JSON value that was a workflow name.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

fn rewrite_plan_json(connection: &Connection) -> Result<(), StepError> {
    let rows: Vec<(String, rusqlite::types::Value)> = {
        let mut statement = connection.prepare("SELECT id, plan_json FROM jobs")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    for (job_id, raw_plan) in rows {
        let text = match raw_plan {
            rusqlite::types::Value::Text(text) => text,
            rusqlite::types::Value::Blob(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => continue,
            },
            _ => continue,
        };
        let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(legacy) = data.shift_remove("workflow") else {
            continue;
        };
        let legacy = python_str(&legacy);
        data.insert(
            "agent".to_string(),
            Value::String(legacy_agent_name(&legacy).to_string()),
        );
        connection.execute(
            "UPDATE jobs SET plan_json = ?1 WHERE id = ?2",
            [python_json_dumps(&Value::Object(data)), job_id],
        )?;
    }
    Ok(())
}

/// Back up a v1 database to `<name>.1.bak*` and migrate it to v2 in one transaction.
pub(crate) fn migrate_v1_to_v2(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 1, |connection| {
        for table in ["jobs", "session_routes", "backend_sessions"] {
            connection.execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN workflow TO agent"
            ))?;
        }
        for table in ["jobs", "session_routes", "backend_sessions"] {
            map_legacy_agent_names(connection, table)?;
        }
        rewrite_plan_json(connection)
    })
}

/// Back up a v2 database to `<name>.2.bak*` and migrate it to v3 in one transaction.
pub(crate) fn migrate_v2_to_v3(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 2, |connection| {
        connection.execute_batch("DROP TABLE IF EXISTS card_moves")?;
        connection.execute_batch("DROP TABLE IF EXISTS card_jobs")?;
        connection.execute_batch("DROP TABLE IF EXISTS cards")?;
        connection.execute_batch("ALTER TABLE attempts ADD COLUMN steps TEXT")?;
        Ok(())
    })
}

/// Back up a v3 database to `<name>.3.bak*` and migrate it to v4 in one transaction.
pub(crate) fn migrate_v3_to_v4(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 3, |connection| {
        connection
            .execute_batch("ALTER TABLE attempts ADD COLUMN reasoning TEXT NOT NULL DEFAULT ''")?;
        Ok(())
    })
}

/// Back up a v4 database to `<name>.4.bak*` and rebuild `attempts` so its reason CHECK accepts `resume`.
///
/// SQLite cannot alter a CHECK, so the rows move through a temporary table. The table is not renamed, because a
/// rename rewrites the `questions.attempt_id` foreign key text. Foreign keys stay off for the transaction so the drop
/// does not null the links.
pub(crate) fn migrate_v4_to_v5(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 4, |connection| {
        connection.execute_batch(&format!(
            "CREATE TEMP TABLE attempts_v4 AS SELECT {ATTEMPT_COLUMNS} FROM attempts"
        ))?;
        connection.execute_batch("DROP TABLE attempts")?;
        connection.execute_batch(&ATTEMPTS_V5_DDL)?;
        connection.execute_batch(&format!(
            "INSERT INTO attempts({ATTEMPT_COLUMNS}) SELECT {ATTEMPT_COLUMNS} FROM attempts_v4"
        ))?;
        connection.execute_batch("DROP TABLE attempts_v4")?;
        connection.execute_batch(ATTEMPTS_INDEX_DDL)?;
        Ok(())
    })
}

/// Back up a v5 database to `<name>.5.bak*` and migrate it to v6 in one transaction.
pub(crate) fn migrate_v5_to_v6(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 5, |connection| {
        connection.execute_batch(
            "ALTER TABLE jobs ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))",
        )?;
        Ok(())
    })
}

/// Back up a v6 database to `<name>.6.bak*` and migrate it to v7 in one transaction.
pub(crate) fn migrate_v6_to_v7(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 6, |connection| {
        connection.execute_batch(&format!(
            "ALTER TABLE attempts ADD COLUMN {NEW_SESSION_COLUMN}"
        ))?;
        Ok(())
    })
}

/// Back up a v7 database to `<name>.7.bak*` and add the board tables and job columns in one transaction.
pub(crate) fn migrate_v7_to_v8(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 7, |connection| {
        for column in JOB_BOARD_COLUMNS {
            connection.execute_batch(&format!("ALTER TABLE jobs ADD COLUMN {column}"))?;
        }
        for statement in BOARD_DDL_V8.iter() {
            connection.execute_batch(statement)?;
        }
        Ok(())
    })
}

/// Back up a v9 database to `<name>.9.bak*` and add `attempts.backend_session_id` in one transaction.
pub(crate) fn migrate_v9_to_v10(path: &Path) -> Result<(), StoreError> {
    migrate_in_place(path, 9, |connection| {
        connection.execute_batch(&format!(
            "ALTER TABLE attempts ADD COLUMN {BACKEND_SESSION_COLUMN}"
        ))?;
        Ok(())
    })
}

#[cfg(test)]
pub(crate) mod testing {
    //! Helpers that the store tests share: fixture loading, state dumps, and constraint checks.

    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use rusqlite::Connection;

    use super::initialize;

    pub(crate) fn digest(path: &Path) -> String {
        crate::config::sha256_bytes(&fs::read(path).unwrap())
    }

    /// Build a database file from SQL text that Python `iterdump` wrote, ending with its `PRAGMA user_version`.
    pub(crate) fn load_fixture(path: &Path, sql: &str) {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(&format!("PRAGMA foreign_keys=OFF;\nBEGIN;\n{sql}\nCOMMIT;"))
            .unwrap();
    }

    pub(crate) fn user_version(path: &Path) -> i64 {
        let connection = Connection::open(path).unwrap();
        connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    /// A database at schema 12 with foreign keys on, like a pool connection.
    pub(crate) fn fresh(dir: &Path) -> Connection {
        let path = dir.join("refract.db");
        initialize(&path).unwrap();
        let connection = Connection::open(path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        connection
    }

    pub(crate) fn tables(connection: &Connection) -> BTreeSet<String> {
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub(crate) fn count(connection: &Connection, sql: &str) -> i64 {
        connection.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// Each row of `SELECT columns FROM from` as the SQL `quote` of its values, joined by a bar.
    pub(crate) fn rows(connection: &Connection, columns: &[&str], from: &str) -> Vec<String> {
        let expression = columns
            .iter()
            .map(|column| format!("quote({column})"))
            .collect::<Vec<_>>()
            .join(" || '|' || ");
        let mut statement = connection
            .prepare(&format!("SELECT {expression} FROM {from}"))
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub(crate) fn assert_rejected(connection: &Connection, sql: &str, needle: &str) {
        match connection.execute_batch(sql) {
            Ok(()) => panic!("SQLite accepted: {sql}"),
            Err(error) => assert!(
                error.to_string().contains(needle),
                "expected {needle:?} in {error} for {sql}"
            ),
        }
    }

    pub(crate) fn seed_job(connection: &Connection, job_id: &str, state: &str) {
        connection
            .execute_batch(
                "INSERT OR IGNORE INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) \
                 VALUES (?1, 'p', 'advise', 'x', 's', 'hi', ?2, '{}', 'now', 'now')",
                [job_id, state],
            )
            .unwrap();
    }

    pub(crate) fn seed_board(connection: &Connection) {
        connection
            .execute_batch(
                "INSERT INTO boards(id, project_id, slug, status, created_at, updated_at) VALUES ('b', 'p', 'plan', 'ACTIVE', 'now', 'now');
                 INSERT INTO phases(board_id, number, updated_at) VALUES ('b', 1, 'now')",
            )
            .unwrap();
    }

    pub(crate) fn insert_post(
        connection: &Connection,
        kind: &str,
        author_job_id: Option<&str>,
    ) -> rusqlite::Result<usize> {
        connection.execute(
            "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) \
             VALUES ('b', 1, 'job', ?1, ?2, 'body', 'now')",
            rusqlite::params![author_job_id, kind],
        )
    }

    /// Render the schema and every row in the format of the expected literals that Python produced.
    ///
    /// `board_debt.created_at` is the migration time, so it reads `NOW`.
    pub(crate) fn dump_state(path: &Path) -> String {
        let connection = Connection::open(path).unwrap();
        if count(
            &connection,
            "SELECT count(*) FROM sqlite_master WHERE name='board_debt'",
        ) > 0
        {
            connection
                .execute("UPDATE board_debt SET created_at='NOW'", [])
                .unwrap();
        }
        let mut out = format!(
            "user_version={}\n",
            count(&connection, "PRAGMA user_version")
        );
        let mut statement = connection
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY name")
            .unwrap();
        let master: Vec<(String, String, String, Option<String>)> = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (kind, name, table, sql) in master {
            out.push_str(&format!(
                "[{kind} {name} {table}]\n{}\n",
                sql.as_deref().unwrap_or("<null>")
            ));
        }
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let names: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for name in names {
            let mut statement = connection
                .prepare(&format!("SELECT name FROM pragma_table_info('{name}')"))
                .unwrap();
            let columns: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let expression = columns
                .iter()
                .map(|column| format!("quote({column})"))
                .collect::<Vec<_>>()
                .join(" || '|' || ");
            out.push_str(&format!("table {name}\n"));
            let mut statement = connection
                .prepare(&format!("SELECT {expression} FROM {name} ORDER BY rowid"))
                .unwrap();
            let rows: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            for row in rows {
                out.push_str(&row);
                out.push('\n');
            }
        }
        out
    }

    /// Check that a migrated database has the columns and indexes of a fresh one.
    pub(crate) fn assert_matches_fresh_schema(path: &Path) {
        let scratch = tempfile::tempdir().unwrap();
        let fresh_path = scratch.path().join("fresh.db");
        initialize(&fresh_path).unwrap();
        let shape = |path: &Path| -> Vec<String> {
            let connection = Connection::open(path).unwrap();
            let mut statement = connection
                .prepare("SELECT type, name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name")
                .unwrap();
            let objects: Vec<(String, String)> = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let mut shape = Vec::new();
            for (kind, name) in objects {
                if kind == "table" {
                    let mut info = connection
                        .prepare(&format!(
                            "SELECT cid, name, type, \"notnull\", dflt_value, pk FROM pragma_table_info('{name}')"
                        ))
                        .unwrap();
                    let columns: Vec<String> = info
                        .query_map([], |row| {
                            Ok(format!(
                                "{}|{}|{}|{}|{:?}|{}",
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, i64>(5)?
                            ))
                        })
                        .unwrap()
                        .map(Result::unwrap)
                        .collect();
                    shape.push(format!("table {name}: {}", columns.join("; ")));
                } else {
                    shape.push(format!("{kind} {name}"));
                }
            }
            shape
        };
        assert_eq!(shape(path), shape(&fresh_path));
    }

    /// Write a database at user_version `version` with one table, and with its -wal and -shm beside it when `wal` is true.
    pub(crate) fn make_legacy(path: &Path, version: i64, wal: bool) {
        let parent = path.parent().unwrap();
        let scratch = parent.join(format!(".scratch-{version}"));
        fs::create_dir(&scratch).unwrap();
        let legacy = scratch.join("legacy.db");
        {
            let connection = Connection::open(&legacy).unwrap();
            connection
                .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
                .unwrap();
            connection
                .execute_batch(&format!("PRAGMA user_version={version}"))
                .unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE legacy (id INTEGER PRIMARY KEY, note TEXT); INSERT INTO legacy(note) VALUES ('kept')",
                )
                .unwrap();
            if wal {
                for suffix in ["", "-wal", "-shm"] {
                    fs::copy(
                        scratch.join(format!("legacy.db{suffix}")),
                        format!("{}{suffix}", path.display()),
                    )
                    .unwrap();
                }
            }
        }
        if !wal {
            let connection = Connection::open(&legacy).unwrap();
            connection
                .query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))
                .unwrap();
            drop(connection);
            fs::copy(&legacy, path).unwrap();
        }
        fs::remove_dir_all(&scratch).unwrap();
    }

    pub(crate) fn backup_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".bak"))
            .collect();
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::io;

    use super::testing::*;
    use super::*;

    const CURRENT_TABLES: [&str; 17] = [
        "attempts",
        "backend_sessions",
        "board_debt",
        "board_reads",
        "boards",
        "checkpoints",
        "claims",
        "jobs",
        "mentions",
        "phases",
        "posts",
        "projects",
        "pulls",
        "questions",
        "session_routes",
        "target_health",
        "workspaces",
    ];

    fn current_tables() -> std::collections::BTreeSet<String> {
        CURRENT_TABLES.iter().map(|name| name.to_string()).collect()
    }

    fn column_infos(
        connection: &Connection,
        table: &str,
    ) -> Vec<(String, String, i64, Option<String>)> {
        let mut statement = connection
            .prepare(&format!(
                "SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('{table}')"
            ))
            .unwrap();
        statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn column(connection: &Connection, table: &str, name: &str) -> (String, i64, Option<String>) {
        column_infos(connection, table)
            .into_iter()
            .find(|info| info.0 == name)
            .map(|info| (info.1, info.2, info.3))
            .unwrap_or_else(|| panic!("no column {name} in {table}"))
    }

    #[test]
    fn rust_created_ddl_equals_the_frozen_schema12_sql() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        let mut statement = connection
            .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY rowid")
            .unwrap();
        let actual: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let frozen = include_str!("../../../../../server/tests/e2e/schema12.sql");
        let body: String = frozen
            .lines()
            .filter(|line| !line.starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut expected: Vec<String> = body
            .split(";\n")
            .map(|statement| statement.trim().trim_end_matches(';').to_string())
            .filter(|statement| !statement.is_empty())
            .collect();
        assert_eq!(expected.pop().as_deref(), Some("PRAGMA user_version = 12"));
        assert_eq!(actual.len(), expected.len());
        for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(actual, expected, "statement {index} differs");
        }
        assert_eq!(count(&connection, "PRAGMA user_version"), SCHEMA_VERSION);
    }

    #[test]
    fn fresh_database_is_schema_v12_with_the_current_columns() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        assert_eq!(count(&connection, "PRAGMA user_version"), 12);
        assert_eq!(count(&connection, "PRAGMA foreign_keys"), 1);
        assert_eq!(tables(&connection), current_tables());
        assert_eq!(
            column(&connection, "jobs", "dismissed"),
            ("INTEGER".to_string(), 1, Some("0".to_string()))
        );
        assert_eq!(
            column(&connection, "jobs", "workspace_root"),
            ("TEXT".to_string(), 0, None)
        );
        assert_eq!(
            column(&connection, "jobs", "session_key"),
            ("TEXT".to_string(), 0, None)
        );
        assert_eq!(
            column(&connection, "checkpoints", "source"),
            ("TEXT".to_string(), 1, Some("'checkout'".to_string()))
        );
        assert_eq!(
            column_infos(&connection, "checkpoints").last().unwrap().0,
            "paths"
        );
        assert_eq!(
            column(&connection, "checkpoints", "paths"),
            ("TEXT".to_string(), 0, None)
        );
        let names = |table: &str| -> Vec<String> {
            column_infos(&connection, table)
                .into_iter()
                .map(|info| info.0)
                .collect()
        };
        assert_eq!(
            names("workspaces"),
            [
                "id",
                "board_id",
                "phase",
                "root",
                "base_checkpoint",
                "state",
                "created_at",
                "updated_at"
            ]
        );
        assert_eq!(
            names("pulls"),
            [
                "board_id",
                "consumer_phase",
                "producer_phase",
                "checkpoint_id",
                "created_at"
            ]
        );
        assert_eq!(
            column(&connection, "attempts", "steps"),
            ("TEXT".to_string(), 0, None)
        );
        assert_eq!(
            column(&connection, "attempts", "reasoning"),
            ("TEXT".to_string(), 1, Some("''".to_string()))
        );
        let attempts = names("attempts");
        assert_eq!(
            &attempts[attempts.len() - 2..],
            ["new_session", "backend_session_id"]
        );
        assert_eq!(
            column(&connection, "attempts", "new_session"),
            ("INTEGER".to_string(), 0, None)
        );
        assert_eq!(
            column(&connection, "attempts", "backend_session_id"),
            ("TEXT".to_string(), 0, None)
        );
        for removed in [
            "job_metrics",
            "telemetry_outbox",
            "sessions",
            "target_sessions",
            "cards",
            "card_jobs",
            "card_moves",
        ] {
            assert!(!tables(&connection).contains(removed));
        }
    }

    #[test]
    fn initialize_keeps_a_v12_database_and_makes_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        connection
            .execute_batch("INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')")
            .unwrap();
        drop(connection);
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            count(&connection, "SELECT count(*) FROM projects WHERE root='/p'"),
            1
        );
        assert!(backup_names(dir.path()).is_empty());
    }

    #[test]
    fn check_constraints_reject_unknown_values() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        for sql in [
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at) VALUES ('b', 'p', 'w', 'x', 's', 'hi', 'bogus', '{}', 'now', 'now')",
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'bogus', 't', 'running', 'now')",
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'initial', 't', 'bogus', 'now')",
            "INSERT INTO attempts(job_id, seq, reason, target, state, replay_safe, started_at) VALUES ('j', 1, 'initial', 't', 'running', 2, 'now')",
            "INSERT INTO questions(job_id, text, state, asked_at) VALUES ('j', 'q', 'bogus', 'now')",
            "INSERT INTO target_health(target_id, consecutive_failures) VALUES ('t', -1)",
            "INSERT INTO target_health(target_id, cooldown_s) VALUES ('t', -1)",
            "UPDATE jobs SET failure_kind='bogus' WHERE id='j'",
            "UPDATE jobs SET dismissed=2 WHERE id='j'",
            "UPDATE jobs SET dismissed=-1 WHERE id='j'",
        ] {
            assert_rejected(&connection, sql, "CHECK");
        }
    }

    #[test]
    fn attempts_and_questions_cascade_with_the_job_and_seq_is_unique() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        connection
            .execute_batch("INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'initial', 't', 'running', 'now')")
            .unwrap();
        assert_rejected(
            &connection,
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'retry', 't', 'running', 'now')",
            "UNIQUE",
        );
        connection
            .execute_batch("INSERT INTO questions(job_id, text, state, asked_at) VALUES ('j', 'q', 'open', 'now'); DELETE FROM jobs WHERE id='j'")
            .unwrap();
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM attempts"), 0);
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM questions"), 0);
    }

    #[test]
    fn posts_accept_the_v9_kinds_and_allow_one_result_post_for_each_job() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        seed_job(&connection, "k", "queued");
        seed_board(&connection);
        for kind in ["result", "question", "answer"] {
            insert_post(&connection, kind, Some("k")).unwrap();
        }
        let message = |result: rusqlite::Result<usize>| result.unwrap_err().to_string();
        assert!(message(insert_post(&connection, "chat", Some("j"))).contains("CHECK"));
        assert!(message(insert_post(&connection, "result", Some("k"))).contains("UNIQUE"));
        insert_post(&connection, "result", Some("j")).unwrap();
        insert_post(&connection, "result", None).unwrap();
        insert_post(&connection, "result", None).unwrap();
        insert_post(&connection, "question", Some("k")).unwrap();
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM posts WHERE kind = 'result'"
            ),
            4
        );
    }

    #[test]
    fn jobs_owner_defaults_to_daemon_and_accepts_only_daemon_or_host() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        let owner = |connection: &Connection| -> String {
            connection
                .query_row("SELECT owner FROM jobs WHERE id = 'j'", [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        assert_eq!(owner(&connection), "daemon");
        connection
            .execute_batch("UPDATE jobs SET owner = 'host' WHERE id = 'j'")
            .unwrap();
        assert_eq!(owner(&connection), "host");
        for value in ["other", "", "Host"] {
            assert_rejected(
                &connection,
                &format!("UPDATE jobs SET owner = '{value}' WHERE id = 'j'"),
                "CHECK",
            );
        }
        assert_rejected(
            &connection,
            "UPDATE jobs SET owner = NULL WHERE id = 'j'",
            "NOT NULL",
        );
    }

    #[test]
    fn phase_review_statuses_are_checked_and_debt_rows_cascade_with_their_phase_and_board() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        seed_board(&connection);
        for column in ["spec_status", "quality_status"] {
            for value in ["'PASS'", "'PASS_WITH_DEBT'", "'FAIL'", "NULL"] {
                connection
                    .execute_batch(&format!(
                        "UPDATE phases SET {column} = {value} WHERE board_id = 'b'"
                    ))
                    .unwrap();
            }
            assert_rejected(
                &connection,
                &format!("UPDATE phases SET {column} = 'pass' WHERE board_id = 'b'"),
                "CHECK",
            );
        }
        let insert_debt = |phase: i64| {
            format!(
                "INSERT INTO board_debt(board_id, phase, item, owner, created_at) VALUES ('b', {phase}, 'i', 'user', 'now')"
            )
        };
        assert_rejected(&connection, &insert_debt(9), "FOREIGN KEY");
        connection.execute_batch(&insert_debt(1)).unwrap();
        connection
            .execute_batch("DELETE FROM boards WHERE id = 'b'")
            .unwrap();
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM board_debt"), 0);
    }

    #[test]
    fn v11_checks_accept_handoff_waiting_accepted_workspace_states_and_checkpoint_source() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fresh(dir.path());
        seed_job(&connection, "j", "queued");
        seed_board(&connection);
        insert_post(&connection, "handoff", Some("j")).unwrap();
        for status in ["waiting", "accepted"] {
            connection
                .execute_batch(&format!(
                    "UPDATE phases SET status = '{status}' WHERE board_id = 'b' AND number = 1"
                ))
                .unwrap();
        }
        assert_rejected(
            &connection,
            "UPDATE phases SET status = 'bogus' WHERE board_id = 'b' AND number = 1",
            "CHECK",
        );
        connection
            .execute_batch("UPDATE jobs SET workspace_root = '/ws/a' WHERE id = 'j'")
            .unwrap();
        let root: String = connection
            .query_row(
                "SELECT workspace_root FROM jobs WHERE id = 'j'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(root, "/ws/a");
        connection
            .execute_batch("INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at) VALUES ('c0', 'b', 1, 'base', 'sha', 1, 2, 't0')")
            .unwrap();
        let source: String = connection
            .query_row(
                "SELECT source FROM checkpoints WHERE id = 'c0'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source, "checkout");
        let insert_checkpoint = |id: &str, source: &str| {
            format!(
                "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at, source) VALUES ('{id}', 'b', 1, 'handoff', 'sha', 1, 2, 't1', '{source}')"
            )
        };
        connection
            .execute_batch(&insert_checkpoint("c1", "workspace"))
            .unwrap();
        assert_rejected(&connection, &insert_checkpoint("c2", "other"), "CHECK");
        let insert_workspace = |id: &str, state: &str| {
            format!(
                "INSERT INTO workspaces(id, board_id, phase, root, base_checkpoint, state, created_at, updated_at) VALUES ('{id}', 'b', 1, '/ws/1', 'c0', '{state}', 't0', 't0')"
            )
        };
        for state in ["creating", "ready", "failed", "removing", "removed"] {
            connection
                .execute_batch("DELETE FROM workspaces WHERE id = 'w1'")
                .unwrap();
            connection
                .execute_batch(&insert_workspace("w1", state))
                .unwrap();
        }
        assert_rejected(&connection, &insert_workspace("w2", "bogus"), "CHECK");
        assert_rejected(&connection, &insert_workspace("w2", "creating"), "UNIQUE");
        connection
            .execute_batch(
                "INSERT INTO phases(board_id, number, updated_at) VALUES ('b', 2, 'now')",
            )
            .unwrap();
        connection
            .execute_batch("INSERT INTO pulls(board_id, consumer_phase, producer_phase, checkpoint_id, created_at) VALUES ('b', 2, 1, 'c1', 't2')")
            .unwrap();
        connection
            .execute_batch("DELETE FROM boards WHERE id = 'b'")
            .unwrap();
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM workspaces"), 0);
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM pulls"), 0);
    }

    #[test]
    fn other_user_versions_are_renamed_with_wal_and_shm() {
        for version in [21, 13, 0] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("refract.db");
            make_legacy(&path, version, true);
            let before: Vec<String> = ["", "-wal", "-shm"]
                .iter()
                .map(|suffix| digest(Path::new(&format!("{}{suffix}", path.display()))))
                .collect();
            initialize(&path).unwrap();
            let backup = format!("{}.{version}.bak", path.display());
            for (suffix, before) in ["", "-wal", "-shm"].iter().zip(&before) {
                assert_eq!(
                    &digest(Path::new(&format!("{backup}{suffix}"))),
                    before,
                    "version {version}"
                );
            }
            let connection = Connection::open(&path).unwrap();
            assert_eq!(count(&connection, "PRAGMA user_version"), SCHEMA_VERSION);
            assert_eq!(tables(&connection), current_tables());
            let legacy = Connection::open(&backup).unwrap();
            let note: String = legacy
                .query_row("SELECT note FROM legacy", [], |row| row.get(0))
                .unwrap();
            assert_eq!(note, "kept");
        }
    }

    #[test]
    fn missing_wal_and_shm_are_replaced_by_empty_backup_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        make_legacy(&path, 21, false);
        assert!(!Path::new(&format!("{}-wal", path.display())).exists());
        initialize(&path).unwrap();
        assert_eq!(
            backup_names(dir.path()),
            [
                "refract.db.21.bak",
                "refract.db.21.bak-shm",
                "refract.db.21.bak-wal"
            ]
        );
        let backup = format!("{}.21.bak", path.display());
        assert_eq!(fs::read(format!("{backup}-wal")).unwrap(), b"");
        assert_eq!(fs::read(format!("{backup}-shm")).unwrap(), b"");
        let legacy = Connection::open(&backup).unwrap();
        assert_eq!(count(&legacy, "PRAGMA user_version"), 21);
        let note: String = legacy
            .query_row("SELECT note FROM legacy", [], |row| row.get(0))
            .unwrap();
        assert_eq!(note, "kept");
        assert_eq!(
            count(&Connection::open(&path).unwrap(), "PRAGMA user_version"),
            SCHEMA_VERSION
        );
    }

    #[test]
    fn an_existing_backup_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        let first = dir.path().join("refract.db.21.bak");
        fs::write(&first, b"older backup").unwrap();
        make_legacy(&path, 21, false);
        initialize(&path).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"older backup");
        assert_eq!(
            backup_names(dir.path()),
            [
                "refract.db.21.bak",
                "refract.db.21.bak.1",
                "refract.db.21.bak.1-shm",
                "refract.db.21.bak.1-wal"
            ]
        );
        let legacy = Connection::open(dir.path().join("refract.db.21.bak.1")).unwrap();
        let note: String = legacy
            .query_row("SELECT note FROM legacy", [], |row| row.get(0))
            .unwrap();
        assert_eq!(note, "kept");
    }

    #[test]
    fn an_empty_database_file_is_used_without_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::File::create(&path).unwrap();
        initialize(&path).unwrap();
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        assert!(backup_names(dir.path()).is_empty());
    }

    #[test]
    fn a_failed_schema_creation_leaves_no_half_built_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        let broken = DDL.replace(
            "PRAGMA user_version",
            "CREATE TABLE broken (;\nPRAGMA user_version",
        );
        let error = create_fresh(&path, &broken).unwrap_err();
        assert!(matches!(error, StoreError::Sqlite(_)), "{error}");
        let connection = Connection::open(&path).unwrap();
        assert_eq!(count(&connection, "PRAGMA user_version"), 0);
        assert!(tables(&connection).is_empty());
    }

    #[test]
    fn retire_does_not_pair_the_backup_with_an_unrelated_existing_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        make_legacy(&path, 21, false);
        let stray = dir.path().join("refract.db.21.bak-wal");
        fs::write(&stray, b"unrelated wal").unwrap();
        initialize(&path).unwrap();
        assert_eq!(fs::read(&stray).unwrap(), b"unrelated wal");
        assert!(!dir.path().join("refract.db.21.bak").exists());
        assert!(!dir.path().join("refract.db.21.bak-shm").exists());
        let backup = Connection::open(dir.path().join("refract.db.21.bak.1")).unwrap();
        let note: String = backup
            .query_row("SELECT note FROM legacy", [], |row| row.get(0))
            .unwrap();
        assert_eq!(note, "kept");
    }

    #[cfg(unix)]
    #[test]
    fn retire_leaves_a_dangling_symlink_backup_intact_and_uses_the_next_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        make_legacy(&path, 21, false);
        let dangling = dir.path().join("refract.db.21.bak");
        std::os::unix::fs::symlink(dir.path().join("missing-target"), &dangling).unwrap();
        initialize(&path).unwrap();
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!dir.path().join("missing-target").exists());
        let backup = Connection::open(dir.path().join("refract.db.21.bak.1")).unwrap();
        let note: String = backup
            .query_row("SELECT note FROM legacy", [], |row| row.get(0))
            .unwrap();
        assert_eq!(note, "kept");
    }

    #[test]
    fn fresh_and_existing_databases_have_the_stats_index_without_bumping_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let index_count = |connection: &Connection| {
            count(
                connection,
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='jobs_state_finished_idx'",
            )
        };
        let connection = Connection::open(&path).unwrap();
        assert_eq!(index_count(&connection), 1);
        connection
            .execute_batch("DROP INDEX jobs_state_finished_idx")
            .unwrap();
        assert_eq!(index_count(&connection), 0);
        drop(connection);
        initialize(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(index_count(&connection), 1);
        assert_eq!(count(&connection, "PRAGMA user_version"), SCHEMA_VERSION);
        assert!(backup_names(dir.path()).is_empty());
    }

    #[test]
    fn probe_version_reads_a_database_and_leaves_no_scratch_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        assert_eq!(probe_version(&path).unwrap(), None);
        initialize(&path).unwrap();
        let before = digest(&path);
        assert_eq!(probe_version(&path).unwrap(), Some(SCHEMA_VERSION));
        assert_eq!(digest(&path), before);
        let scratch = fs::read_dir(dir.path())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".version-probe-")
            })
            .count();
        assert_eq!(scratch, 0);
    }

    #[test]
    fn probe_version_retries_a_permission_error_from_a_pending_wal_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"x").unwrap();
        let calls = Cell::new(0);
        let flaky = |_: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                return Err(StoreError::Io(io::Error::from(
                    io::ErrorKind::PermissionDenied,
                )));
            }
            Ok(5)
        };
        assert_eq!(probe_version_with(&path, &flaky).unwrap(), Some(5));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn probe_version_raises_the_permission_error_after_three_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        fs::write(&path, b"x").unwrap();
        let calls = Cell::new(0);
        let denied = |_: &Path| {
            calls.set(calls.get() + 1);
            Err(StoreError::Io(io::Error::from(
                io::ErrorKind::PermissionDenied,
            )))
        };
        let error = probe_version_with(&path, &denied).unwrap_err();
        assert!(
            matches!(&error, StoreError::Io(io) if io.kind() == io::ErrorKind::PermissionDenied)
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn probe_version_restarts_when_the_wal_vanishes_after_the_existence_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let calls = Cell::new(0);
        let vanishing = |path: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                return Err(StoreError::Io(io::Error::from(io::ErrorKind::NotFound)));
            }
            probe_scratch_copy(path)
        };
        assert_eq!(
            probe_version_with(&path, &vanishing).unwrap(),
            Some(SCHEMA_VERSION)
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn probe_version_gives_up_after_three_attempts_when_the_wal_always_vanishes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        initialize(&path).unwrap();
        let calls = Cell::new(0);
        let vanished = |_: &Path| {
            calls.set(calls.get() + 1);
            Err(StoreError::Io(io::Error::from(io::ErrorKind::NotFound)))
        };
        let error = probe_version_with(&path, &vanished).unwrap_err();
        assert!(matches!(&error, StoreError::Io(io) if io.kind() == io::ErrorKind::NotFound));
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn v1_database_migrates_to_v12_like_python_with_backups_and_every_row_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V1_FIXTURE);
        assert_eq!(user_version(&path), 1);
        let before = digest(&path);
        initialize(&path).unwrap();
        assert_eq!(digest(&dir.path().join("refract.db.1.bak")), before);
        for version in 2..=11 {
            assert!(
                dir.path()
                    .join(format!("refract.db.{version}.bak"))
                    .exists(),
                "backup {version}"
            );
        }
        assert_eq!(dump_state(&path), V1_EXPECTED);
        assert_matches_fresh_schema(&path);
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            super::super::schema_v9::foreign_key_violations(&connection).unwrap(),
            0
        );
    }

    #[test]
    fn migrate_v1_to_v2_alone_writes_version_2_and_initialize_resumes_to_v12() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V1_FIXTURE);
        migrate_v1_to_v2(&path).unwrap();
        assert!(dir.path().join("refract.db.1.bak").exists());
        assert_eq!(user_version(&path), 2);
        assert!(tables(&Connection::open(&path).unwrap()).contains("cards"));
        initialize(&path).unwrap();
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        assert_eq!(tables(&Connection::open(&path).unwrap()), current_tables());
        assert_eq!(dump_state(&path), V1_EXPECTED);
    }

    #[test]
    fn v1_migration_maps_legacy_names_and_rewrites_the_plan_like_python() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V1_FIXTURE);
        initialize(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        let mut statement = connection
            .prepare("SELECT id, agent, plan_json FROM jobs ORDER BY id")
            .unwrap();
        let rows: Vec<(String, String, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let agents: Vec<&str> = rows.iter().map(|row| row.1.as_str()).collect();
        assert_eq!(agents, ["worker", "review", "advise", "general"]);
        assert_eq!(
            rows[0].2,
            r#"{"profile": "default", "selection": {"targets": ["t1"]}, "targets": [], "agent": "worker"}"#
        );
        let routes: Vec<String> = {
            let mut statement = connection
                .prepare("SELECT agent FROM session_routes ORDER BY rowid")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(routes, ["worker", "review", "advise", "general"]);
    }

    #[test]
    fn v1_migration_failure_rolls_back_in_one_transaction_and_names_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V1_FIXTURE);
        // A second `agent` column makes the rename step fail after the backup exists.
        Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE jobs ADD COLUMN agent TEXT")
            .unwrap();
        let before = digest(&path);
        let error = initialize(&path).unwrap_err();
        assert!(matches!(error, StoreError::Migration { .. }));
        assert!(error.to_string().contains("refract.db.1.bak"), "{error}");
        assert!(
            error
                .to_string()
                .starts_with("Database migration from v1 to v2 failed; backup at ")
        );
        assert_eq!(digest(&path), before);
        assert!(dir.path().join("refract.db.1.bak").exists());
        assert_eq!(user_version(&path), 1);
        let connection = Connection::open(&path).unwrap();
        let names: Vec<String> = column_infos(&connection, "jobs")
            .into_iter()
            .map(|info| info.0)
            .collect();
        assert!(names.contains(&"workflow".to_string()));
    }

    #[test]
    fn v9_database_migrates_to_v12_like_python_and_adds_null_backend_session_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V9_FIXTURE);
        assert_eq!(user_version(&path), 9);
        let connection = Connection::open(&path).unwrap();
        assert_rejected(
            &connection,
            "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES ('b1', 1, 'job', 'j2', 'handoff', 'h', 't')",
            "CHECK",
        );
        drop(connection);
        let before = digest(&path);
        initialize(&path).unwrap();
        assert_eq!(digest(&dir.path().join("refract.db.9.bak")), before);
        assert!(dir.path().join("refract.db.10.bak").exists());
        assert!(dir.path().join("refract.db.11.bak").exists());
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM attempts WHERE backend_session_id IS NULL"
            ),
            2
        );
        assert_eq!(count(&connection, "SELECT COUNT(*) FROM attempts"), 2);
        assert_eq!(
            super::super::schema_v9::foreign_key_violations(&connection).unwrap(),
            0
        );
        drop(connection);
        assert_eq!(dump_state(&path), V9_EXPECTED);
        assert_matches_fresh_schema(&path);
    }

    #[test]
    fn migrate_v9_to_v10_alone_adds_only_the_backend_session_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        load_fixture(&path, V9_FIXTURE);
        migrate_v9_to_v10(&path).unwrap();
        assert_eq!(user_version(&path), 10);
        assert!(dir.path().join("refract.db.9.bak").exists());
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            column(&connection, "attempts", "backend_session_id"),
            ("TEXT".to_string(), 0, None)
        );
        assert_eq!(
            count(
                &connection,
                "SELECT COUNT(*) FROM sqlite_master WHERE name='workspaces'"
            ),
            0
        );
    }

    #[test]
    fn initialize_never_writes_a_version_above_12() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refract.db");
        make_legacy(&path, 13, false);
        initialize(&path).unwrap();
        assert_eq!(user_version(&path), 12);
        assert_eq!(SCHEMA_VERSION, 12);
        assert_eq!(user_version(&dir.path().join("refract.db.13.bak")), 13);
    }
}

#[cfg(test)]
pub(crate) const V1_FIXTURE: &str = r####"CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback')),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
INSERT INTO "attempts" VALUES(10,'j1',1,'initial','t1','claude','m1','succeeded',NULL,0,'now',NULL,120,NULL,NULL,42,NULL,NULL,NULL);
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        workflow TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, workflow, target_key)
    );
INSERT INTO "backend_sessions" VALUES('p1','s1','implement','t1','bs-implement','now');
INSERT INTO "backend_sessions" VALUES('p1','s1','review','t1','bs-review','now');
INSERT INTO "backend_sessions" VALUES('p1','s1','consult','t1','bs-consult','now');
INSERT INTO "backend_sessions" VALUES('p1','s1','other','t1','bs-other','now');
CREATE TABLE card_jobs (
        card_id TEXT NOT NULL REFERENCES cards(id),
        job_id TEXT NOT NULL,
        linked_at TEXT NOT NULL,
        PRIMARY KEY (card_id, job_id)
    );
INSERT INTO "card_jobs" VALUES('c1','j1','now');
CREATE TABLE card_moves (
        id INTEGER PRIMARY KEY,
        card_id TEXT NOT NULL REFERENCES cards(id),
        from_state TEXT CHECK (from_state IS NULL OR from_state IN ('todo', 'in_progress', 'in_review', 'done', 'cancelled')),
        to_state TEXT NOT NULL CHECK (to_state IN ('todo', 'in_progress', 'in_review', 'done', 'cancelled')),
        note TEXT NOT NULL DEFAULT '',
        at TEXT NOT NULL
    );
INSERT INTO "card_moves" VALUES(1,'c1',NULL,'todo','','now');
CREATE TABLE cards (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        state TEXT NOT NULL CHECK (state IN ('todo', 'in_progress', 'in_review', 'done', 'cancelled')),
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );
INSERT INTO "cards" VALUES('c1','p1','Card title','Card body','todo','now','now');
CREATE TABLE jobs (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL REFERENCES projects(id),
        workflow TEXT NOT NULL,
        profile TEXT NOT NULL,
        target_pin TEXT NOT NULL DEFAULT '',
        session TEXT NOT NULL,
        fresh INTEGER NOT NULL DEFAULT 0 CHECK (fresh IN (0, 1)),
        from_job TEXT NOT NULL DEFAULT '',
        prompt TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
INSERT INTO "jobs" VALUES('j1','p1','implement','default','','s1',0,'','do work','succeeded',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "workflow": "implement", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now');
INSERT INTO "jobs" VALUES('j2','p1','review','default','','s1',0,'','do work','succeeded',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "workflow": "review", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now');
INSERT INTO "jobs" VALUES('j3','p1','consult','default','','s1',0,'','do work','succeeded',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "workflow": "consult", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now');
INSERT INTO "jobs" VALUES('j4','p1','other','default','','s1',0,'','do work','succeeded',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "workflow": "other", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now');
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    );
INSERT INTO "projects" VALUES('p1','/repo','now');
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    );
INSERT INTO "questions" VALUES(20,'j1',10,'proceed?','answered','yes','now','later');
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        workflow TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, workflow)
    );
INSERT INTO "session_routes" VALUES('p1','s1','implement','t1','now');
INSERT INTO "session_routes" VALUES('p1','s1','review','t1','now');
INSERT INTO "session_routes" VALUES('p1','s1','consult','t1','now');
INSERT INTO "session_routes" VALUES('p1','s1','other','t1','now');
CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    );
INSERT INTO "target_health" VALUES('t1',2,'2030-01-01T00:00:00Z','2026-01-01T00:00:00Z',60,'j1');
CREATE INDEX jobs_state_idx ON jobs(state, created_at);
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at);
CREATE INDEX attempts_job_idx ON attempts(job_id, seq);
CREATE INDEX questions_job_idx ON questions(job_id, state);
CREATE INDEX cards_project_idx ON cards(project_id, updated_at);
CREATE INDEX card_moves_card_idx ON card_moves(card_id, id);
CREATE INDEX card_jobs_job_idx ON card_jobs(job_id);
PRAGMA user_version = 1;
"####;

#[cfg(test)]
pub(crate) const V1_EXPECTED: &str = r####"user_version=12
[table attempts attempts]
CREATE TABLE attempts (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback', 'resume')),
    target TEXT NOT NULL,
    backend TEXT NOT NULL DEFAULT '',
    model TEXT,
    state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
    failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
    reasoning TEXT NOT NULL DEFAULT '', new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)), backend_session_id TEXT,
    UNIQUE (job_id, seq)
)
[index attempts_job_idx attempts]
CREATE INDEX attempts_job_idx ON attempts(job_id, seq)
[table backend_sessions backend_sessions]
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    )
[table board_debt board_debt]
CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[index board_debt_board_idx board_debt]
CREATE INDEX board_debt_board_idx ON board_debt(board_id, id)
[table board_reads board_reads]
CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
)
[table boards boards]
CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'BLOCKED', 'DONE')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
)
[table checkpoints checkpoints]
CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
, source TEXT NOT NULL DEFAULT 'checkout' CHECK (source IN ('checkout', 'workspace')), paths TEXT)
[index checkpoints_board_idx checkpoints]
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at)
[table claims claims]
CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
)
[index claims_path_idx claims]
CREATE INDEX claims_path_idx ON claims(path_key)
[table jobs jobs]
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
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
    , dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1)), board_id TEXT, phase INTEGER, owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')), workspace_root TEXT, session_key TEXT)
[index jobs_project_idx jobs]
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at)
[index jobs_state_finished_idx jobs]
CREATE INDEX jobs_state_finished_idx ON jobs(state, COALESCE(finished_at, updated_at))
[index jobs_state_idx jobs]
CREATE INDEX jobs_state_idx ON jobs(state, created_at)
[table mentions mentions]
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
)
[index mentions_target_idx mentions]
CREATE INDEX mentions_target_idx ON mentions(target)
[table phases phases]
CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'implementing', 'implemented', 'reviewing', 'done', 'blocked', 'requeued', 'waiting', 'accepted')),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    summary TEXT,
    spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    PRIMARY KEY (board_id, number)
)
[table posts posts]
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer', 'handoff')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)
[index posts_board_idx posts]
CREATE INDEX posts_board_idx ON posts(board_id, id)
[index posts_result_job_idx posts]
CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result'
[table projects projects]
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    )
[table pulls pulls]
CREATE TABLE pulls (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    consumer_phase INTEGER NOT NULL,
    producer_phase INTEGER NOT NULL,
    checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (board_id, consumer_phase, producer_phase),
    FOREIGN KEY (board_id, consumer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE,
    FOREIGN KEY (board_id, producer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[table questions questions]
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    )
[index questions_job_idx questions]
CREATE INDEX questions_job_idx ON questions(job_id, state)
[table session_routes session_routes]
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
    )
[index sqlite_autoindex_attempts_1 attempts]
<null>
[index sqlite_autoindex_backend_sessions_1 backend_sessions]
<null>
[index sqlite_autoindex_board_reads_1 board_reads]
<null>
[index sqlite_autoindex_boards_1 boards]
<null>
[index sqlite_autoindex_boards_2 boards]
<null>
[index sqlite_autoindex_checkpoints_1 checkpoints]
<null>
[index sqlite_autoindex_claims_1 claims]
<null>
[index sqlite_autoindex_jobs_1 jobs]
<null>
[index sqlite_autoindex_mentions_1 mentions]
<null>
[index sqlite_autoindex_phases_1 phases]
<null>
[index sqlite_autoindex_projects_1 projects]
<null>
[index sqlite_autoindex_projects_2 projects]
<null>
[index sqlite_autoindex_pulls_1 pulls]
<null>
[index sqlite_autoindex_session_routes_1 session_routes]
<null>
[index sqlite_autoindex_target_health_1 target_health]
<null>
[index sqlite_autoindex_workspaces_1 workspaces]
<null>
[index sqlite_autoindex_workspaces_2 workspaces]
<null>
[table target_health target_health]
CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    )
[table workspaces workspaces]
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    root TEXT NOT NULL,
    base_checkpoint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('creating', 'ready', 'failed', 'removing', 'removed')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (board_id, phase),
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
table attempts
10|'j1'|1|'initial'|'t1'|'claude'|'m1'|'succeeded'|NULL|0|'now'|NULL|120|NULL|NULL|42|NULL|NULL|NULL|NULL|''|NULL|NULL
table backend_sessions
'p1'|'s1'|'worker'|'t1'|'bs-implement'|'now'
'p1'|'s1'|'review'|'t1'|'bs-review'|'now'
'p1'|'s1'|'advise'|'t1'|'bs-consult'|'now'
'p1'|'s1'|'general'|'t1'|'bs-other'|'now'
table board_debt
table board_reads
table boards
table checkpoints
table claims
table jobs
'j1'|'p1'|'worker'|'default'|''|'s1'|0|''|'do work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "selection": {"targets": ["t1"]}, "targets": [], "agent": "worker"}'|'now'|NULL|NULL|'now'|0|NULL|NULL|'daemon'|NULL|NULL
'j2'|'p1'|'review'|'default'|''|'s1'|0|''|'do work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "selection": {"targets": ["t1"]}, "targets": [], "agent": "review"}'|'now'|NULL|NULL|'now'|0|NULL|NULL|'daemon'|NULL|NULL
'j3'|'p1'|'advise'|'default'|''|'s1'|0|''|'do work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "selection": {"targets": ["t1"]}, "targets": [], "agent": "advise"}'|'now'|NULL|NULL|'now'|0|NULL|NULL|'daemon'|NULL|NULL
'j4'|'p1'|'general'|'default'|''|'s1'|0|''|'do work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "selection": {"targets": ["t1"]}, "targets": [], "agent": "general"}'|'now'|NULL|NULL|'now'|0|NULL|NULL|'daemon'|NULL|NULL
table mentions
table phases
table posts
table projects
'p1'|'/repo'|'now'
table pulls
table questions
20|'j1'|10|'proceed?'|'answered'|'yes'|'now'|'later'
table session_routes
'p1'|'s1'|'worker'|'t1'|'now'
'p1'|'s1'|'review'|'t1'|'now'
'p1'|'s1'|'advise'|'t1'|'now'
'p1'|'s1'|'general'|'t1'|'now'
table target_health
't1'|2|'2030-01-01T00:00:00Z'|'2026-01-01T00:00:00Z'|60|'j1'
table workspaces
"####;

#[cfg(test)]
pub(crate) const V9_FIXTURE: &str = r####"CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback', 'resume')),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
        reasoning TEXT NOT NULL DEFAULT '', new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)),
        UNIQUE (job_id, seq)
    );
INSERT INTO "attempts" VALUES(10,'j1',1,'initial','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'high',NULL);
INSERT INTO "attempts" VALUES(11,'j1',2,'resume','t1','claude','m1','failed',NULL,0,'now',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'',NULL);
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    );
CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
);
INSERT INTO "board_debt" VALUES(1,'b1',1,'Add an index','user','2026-12-24T09:08:58.907352+00:00');
INSERT INTO "board_debt" VALUES(2,'b1',3,'Document it','coordinator','2026-12-24T09:08:58.907352+00:00');
CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
);
INSERT INTO "board_reads" VALUES('b1','job:j2',7);
INSERT INTO "board_reads" VALUES('b1','coordinator',12);
CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'BLOCKED', 'DONE')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
);
INSERT INTO "boards" VALUES('b1','p1','plan','ACTIVE',4,'{"current_phase": 2, "next_action": "review phase 2"}','t0','t1');
INSERT INTO "boards" VALUES('b2','p1','other','ACTIVE',4,'{"next_action": "idle"}','t0','t1');
CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
);
INSERT INTO "checkpoints" VALUES('c1','b1',1,'base','sha',1,2,'t1');
CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
);
INSERT INTO "claims" VALUES('b1',1,'src/a.py','src/a.py');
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
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
        dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))
    , board_id TEXT, phase INTEGER, owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')));
INSERT INTO "jobs" VALUES('j1','p1','worker','default','','s1',0,'','do work','failed',NULL,'','',NULL,0,0,NULL,'{"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []}','now',NULL,NULL,'now',1,NULL,NULL,'daemon');
INSERT INTO "jobs" VALUES('j2','p1','worker','default','','s1',0,'','work','succeeded',NULL,'','',NULL,0,0,NULL,'{}','now',NULL,NULL,'now',0,'b1',1,'daemon');
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
);
INSERT INTO "mentions" VALUES(7,'phase:2');
INSERT INTO "mentions" VALUES(7,'role:review');
INSERT INTO "mentions" VALUES(12,'all');
INSERT INTO "mentions" VALUES(20,'job:j2');
CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'implementing', 'implemented', 'reviewing', 'done', 'blocked', 'requeued')),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL, summary TEXT, spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')), quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    PRIMARY KEY (board_id, number)
);
INSERT INTO "phases" VALUES('b1',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1','Store landed',NULL,NULL);
INSERT INTO "phases" VALUES('b1',2,'Phase 2','todo','[]','[]',NULL,NULL,NULL,NULL,'t1','Tools landed',NULL,NULL);
INSERT INTO "phases" VALUES('b1',3,'Phase 3','todo','[]','[]',NULL,NULL,NULL,NULL,'t1',NULL,NULL,NULL);
INSERT INTO "phases" VALUES('b2',1,'Phase 1','todo','[]','[]',NULL,NULL,NULL,NULL,'t1',NULL,NULL,NULL);
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);
INSERT INTO "posts" VALUES(3,'b1',1,'job','j2','prompt','body 3','t3');
INSERT INTO "posts" VALUES(7,'b1',1,'job','j2','note','body 7','t7');
INSERT INTO "posts" VALUES(12,'b1',NULL,'job','j2','journal','body 12','t12');
INSERT INTO "posts" VALUES(20,'b2',1,'job','j2','decision','body 20','t20');
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    );
INSERT INTO "projects" VALUES('p1','/repo','now');
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    );
INSERT INTO "questions" VALUES(20,'j1',10,'proceed?','open',NULL,'now',NULL);
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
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
CREATE INDEX mentions_target_idx ON mentions(target);
CREATE INDEX claims_path_idx ON claims(path_key);
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at);
CREATE INDEX posts_board_idx ON posts(board_id, id);
CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result';
CREATE INDEX board_debt_board_idx ON board_debt(board_id, id);
PRAGMA user_version = 9;
"####;

#[cfg(test)]
pub(crate) const V9_EXPECTED: &str = r####"user_version=12
[table attempts attempts]
CREATE TABLE attempts (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL CHECK (seq >= 1),
        reason TEXT NOT NULL CHECK (reason IN ('initial', 'retry', 'fresh_session', 'fallback', 'resume')),
        target TEXT NOT NULL,
        backend TEXT NOT NULL DEFAULT '',
        model TEXT,
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
        reasoning TEXT NOT NULL DEFAULT '', new_session INTEGER CHECK (new_session IS NULL OR new_session IN (0, 1)), backend_session_id TEXT,
        UNIQUE (job_id, seq)
    )
[index attempts_job_idx attempts]
CREATE INDEX attempts_job_idx ON attempts(job_id, seq)
[table backend_sessions backend_sessions]
CREATE TABLE backend_sessions (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        target_key TEXT NOT NULL,
        backend_session_id TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent, target_key)
    )
[table board_debt board_debt]
CREATE TABLE board_debt (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    item TEXT NOT NULL,
    owner TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[index board_debt_board_idx board_debt]
CREATE INDEX board_debt_board_idx ON board_debt(board_id, id)
[table board_reads board_reads]
CREATE TABLE board_reads (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    reader TEXT NOT NULL,
    last_post_id INTEGER NOT NULL DEFAULT 0 CHECK (last_post_id >= 0),
    PRIMARY KEY (board_id, reader)
)
[table boards boards]
CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'BLOCKED', 'DONE')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, slug)
)
[table checkpoints checkpoints]
CREATE TABLE checkpoints (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    label TEXT NOT NULL,
    manifest_sha TEXT NOT NULL,
    files INTEGER NOT NULL CHECK (files >= 0),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    created_at TEXT NOT NULL
, source TEXT NOT NULL DEFAULT 'checkout' CHECK (source IN ('checkout', 'workspace')), paths TEXT)
[index checkpoints_board_idx checkpoints]
CREATE INDEX checkpoints_board_idx ON checkpoints(board_id, created_at)
[table claims claims]
CREATE TABLE claims (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    path TEXT NOT NULL,
    path_key TEXT NOT NULL,
    PRIMARY KEY (board_id, phase, path_key)
)
[index claims_path_idx claims]
CREATE INDEX claims_path_idx ON claims(path_key)
[table jobs jobs]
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
        state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
        failure_kind TEXT CHECK (failure_kind IS NULL OR failure_kind IN ('cancelled', 'circuit_open', 'context_overflow', 'request_fatal', 'target_fatal', 'transient')),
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
        dismissed INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))
    , board_id TEXT, phase INTEGER, owner TEXT NOT NULL DEFAULT 'daemon' CHECK (owner IN ('daemon', 'host')), workspace_root TEXT, session_key TEXT)
[index jobs_project_idx jobs]
CREATE INDEX jobs_project_idx ON jobs(project_id, updated_at)
[index jobs_state_finished_idx jobs]
CREATE INDEX jobs_state_finished_idx ON jobs(state, COALESCE(finished_at, updated_at))
[index jobs_state_idx jobs]
CREATE INDEX jobs_state_idx ON jobs(state, created_at)
[table mentions mentions]
CREATE TABLE mentions (
    post_id INTEGER NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (post_id, target)
)
[index mentions_target_idx mentions]
CREATE INDEX mentions_target_idx ON mentions(target)
[table phases phases]
CREATE TABLE phases (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'implementing', 'implemented', 'reviewing', 'done', 'blocked', 'requeued', 'waiting', 'accepted')),
    files_json TEXT NOT NULL DEFAULT '[]',
    depends_json TEXT NOT NULL DEFAULT '[]',
    base_checkpoint TEXT,
    impl_checkpoint TEXT,
    impl_job TEXT,
    review_job TEXT,
    updated_at TEXT NOT NULL,
    summary TEXT,
    spec_status TEXT CHECK (spec_status IS NULL OR spec_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    quality_status TEXT CHECK (quality_status IS NULL OR quality_status IN ('PASS', 'PASS_WITH_DEBT', 'FAIL')),
    PRIMARY KEY (board_id, number)
)
[table posts posts]
CREATE TABLE posts (
    id INTEGER PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('coordinator', 'job', 'user')),
    author_job_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('prompt', 'note', 'journal', 'review', 'message', 'decision', 'result', 'question', 'answer', 'handoff')),
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
)
[index posts_board_idx posts]
CREATE INDEX posts_board_idx ON posts(board_id, id)
[index posts_result_job_idx posts]
CREATE UNIQUE INDEX posts_result_job_idx ON posts(author_job_id) WHERE kind = 'result'
[table projects projects]
CREATE TABLE projects (
        id TEXT PRIMARY KEY,
        root TEXT NOT NULL UNIQUE,
        created_at TEXT NOT NULL
    )
[table pulls pulls]
CREATE TABLE pulls (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    consumer_phase INTEGER NOT NULL,
    producer_phase INTEGER NOT NULL,
    checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (board_id, consumer_phase, producer_phase),
    FOREIGN KEY (board_id, consumer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE,
    FOREIGN KEY (board_id, producer_phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
[table questions questions]
CREATE TABLE questions (
        id INTEGER PRIMARY KEY,
        job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
        attempt_id INTEGER REFERENCES attempts(id) ON DELETE SET NULL,
        text TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'expired')),
        answer TEXT,
        asked_at TEXT NOT NULL,
        answered_at TEXT
    )
[index questions_job_idx questions]
CREATE INDEX questions_job_idx ON questions(job_id, state)
[table session_routes session_routes]
CREATE TABLE session_routes (
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        sticky_target TEXT NOT NULL DEFAULT '',
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, session, agent)
    )
[index sqlite_autoindex_attempts_1 attempts]
<null>
[index sqlite_autoindex_backend_sessions_1 backend_sessions]
<null>
[index sqlite_autoindex_board_reads_1 board_reads]
<null>
[index sqlite_autoindex_boards_1 boards]
<null>
[index sqlite_autoindex_boards_2 boards]
<null>
[index sqlite_autoindex_checkpoints_1 checkpoints]
<null>
[index sqlite_autoindex_claims_1 claims]
<null>
[index sqlite_autoindex_jobs_1 jobs]
<null>
[index sqlite_autoindex_mentions_1 mentions]
<null>
[index sqlite_autoindex_phases_1 phases]
<null>
[index sqlite_autoindex_projects_1 projects]
<null>
[index sqlite_autoindex_projects_2 projects]
<null>
[index sqlite_autoindex_pulls_1 pulls]
<null>
[index sqlite_autoindex_session_routes_1 session_routes]
<null>
[index sqlite_autoindex_target_health_1 target_health]
<null>
[index sqlite_autoindex_workspaces_1 workspaces]
<null>
[index sqlite_autoindex_workspaces_2 workspaces]
<null>
[table target_health target_health]
CREATE TABLE target_health (
        target_id TEXT PRIMARY KEY,
        consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
        circuit_open_until TEXT NOT NULL DEFAULT '',
        last_success_at TEXT NOT NULL DEFAULT '',
        cooldown_s INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_s >= 0),
        probe_job_id TEXT NOT NULL DEFAULT ''
    )
[table workspaces workspaces]
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    phase INTEGER NOT NULL,
    root TEXT NOT NULL,
    base_checkpoint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('creating', 'ready', 'failed', 'removing', 'removed')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (board_id, phase),
    FOREIGN KEY (board_id, phase) REFERENCES phases(board_id, number) ON DELETE CASCADE
)
table attempts
10|'j1'|1|'initial'|'t1'|'claude'|'m1'|'failed'|NULL|0|'now'|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|'high'|NULL|NULL
11|'j1'|2|'resume'|'t1'|'claude'|'m1'|'failed'|NULL|0|'now'|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|NULL|''|NULL|NULL
table backend_sessions
table board_debt
1|'b1'|1|'Add an index'|'user'|'NOW'
2|'b1'|3|'Document it'|'coordinator'|'NOW'
table board_reads
'b1'|'job:j2'|7
'b1'|'coordinator'|12
table boards
'b1'|'p1'|'plan'|'ACTIVE'|4|'{"current_phase": 2, "next_action": "review phase 2"}'|'t0'|'t1'
'b2'|'p1'|'other'|'ACTIVE'|4|'{"next_action": "idle"}'|'t0'|'t1'
table checkpoints
'c1'|'b1'|1|'base'|'sha'|1|2|'t1'|'checkout'|NULL
table claims
'b1'|1|'src/a.py'|'src/a.py'
table jobs
'j1'|'p1'|'worker'|'default'|''|'s1'|0|''|'do work'|'failed'|NULL|''|''|NULL|0|0|NULL|'{"profile": "default", "agent": "worker", "selection": {"targets": ["t1"]}, "targets": []}'|'now'|NULL|NULL|'now'|1|NULL|NULL|'daemon'|NULL|NULL
'j2'|'p1'|'worker'|'default'|''|'s1'|0|''|'work'|'succeeded'|NULL|''|''|NULL|0|0|NULL|'{}'|'now'|NULL|NULL|'now'|0|'b1'|1|'daemon'|NULL|NULL
table mentions
7|'phase:2'
7|'role:review'
12|'all'
20|'job:j2'
table phases
'b1'|1|'Phase 1'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|'Store landed'|NULL|NULL
'b1'|2|'Phase 2'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|'Tools landed'|NULL|NULL
'b1'|3|'Phase 3'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|NULL|NULL|NULL
'b2'|1|'Phase 1'|'todo'|'[]'|'[]'|NULL|NULL|NULL|NULL|'t1'|NULL|NULL|NULL
table posts
3|'b1'|1|'job'|'j2'|'prompt'|'body 3'|'t3'
7|'b1'|1|'job'|'j2'|'note'|'body 7'|'t7'
12|'b1'|NULL|'job'|'j2'|'journal'|'body 12'|'t12'
20|'b2'|1|'job'|'j2'|'decision'|'body 20'|'t20'
table projects
'p1'|'/repo'|'now'
table pulls
table questions
20|'j1'|10|'proceed?'|'open'|NULL|'now'|NULL
table session_routes
table target_health
table workspaces
"####;
