//! Port of `server/src/refract/store/__init__.py`: the SQLite store for jobs, attempts, questions, sessions, target health, and transcripts.

use std::error::Error;
use std::fmt;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Params, Transaction};
use serde_json::{Map, Number, Value};

use crate::models::{ApiError, ErrorCode};

pub mod attempts;
pub mod board_claims;
pub mod board_schema;
pub mod board_views;
pub mod boards;
pub mod database;
pub mod database_boards;
pub mod health;
pub mod job_titles;
pub mod jobs;
pub mod journal;
pub mod pool;
pub mod questions;
pub mod schema;
pub mod schema_support;
pub mod schema_v11;
pub mod schema_v12;
pub mod schema_v9;
pub mod sessions;
pub mod transcripts;
pub mod workspaces;

pub use database::Database;

/// A row as the Python store returns it with `dict(row)`: the column names in query order and JSON-typed values.
pub type Row = Map<String, Value>;

/// An error of the store: SQLite, the file system, a failed migration, or a closed database.
#[derive(Debug)]
pub enum StoreError {
    /// SQLite rejected a statement or the connection.
    Sqlite(rusqlite::Error),
    /// A file operation on the database file or its backups failed.
    Io(std::io::Error),
    /// A migration failed. The message names the versions and the backup, like the Python `RuntimeError`.
    Migration {
        message: String,
        source: Option<Box<dyn Error + Send + Sync>>,
    },
    /// The pool is closed.
    Closed,
    /// The closure that ran on a database thread panicked. The transaction was rolled back.
    Panicked,
    /// An `OrchestrationError` of the store: a code, a message, and the next action.
    Api(ApiError),
    /// A claim overlaps a path that another phase claims.
    ClaimConflict(Box<board_claims::ClaimConflict>),
    /// The Python `ValueError` of a store function.
    Invalid(String),
    /// `JobNotRunning`: the job is missing or no longer running, so it cannot register a question.
    JobNotRunning(String),
    /// `AttemptNotRunning`: the attempt is missing or no longer running, so its steps cannot be updated.
    AttemptNotRunning(String),
}

impl StoreError {
    /// An `invalid_request` error with a next action, like the Python `_invalid` helpers.
    pub(crate) fn invalid(message: impl Into<String>, next_action: impl Into<String>) -> Self {
        StoreError::Api(
            ApiError::new(ErrorCode::InvalidRequest, message).with_next_action(next_action),
        )
    }

    /// An error with another code and a next action.
    pub(crate) fn coded(
        code: ErrorCode,
        message: impl Into<String>,
        next_action: impl Into<String>,
    ) -> Self {
        StoreError::Api(ApiError::new(code, message).with_next_action(next_action))
    }

    /// The API error when this error is an `OrchestrationError`, including a claim conflict.
    pub fn api_error(&self) -> Option<&ApiError> {
        match self {
            StoreError::Api(error) => Some(error),
            StoreError::ClaimConflict(conflict) => Some(&conflict.error),
            _ => None,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(error) => write!(formatter, "{error}"),
            StoreError::Io(error) => write!(formatter, "{error}"),
            StoreError::Migration { message, .. } => formatter.write_str(message),
            StoreError::Closed => formatter.write_str("Cannot operate on a closed database."),
            StoreError::Panicked => formatter.write_str("A database task panicked."),
            StoreError::Api(error) => write!(formatter, "{error}"),
            StoreError::ClaimConflict(conflict) => write!(formatter, "{}", conflict.error),
            StoreError::Invalid(message) => formatter.write_str(message),
            StoreError::JobNotRunning(job_id) | StoreError::AttemptNotRunning(job_id) => {
                formatter.write_str(job_id)
            }
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            StoreError::Sqlite(error) => Some(error),
            StoreError::Io(error) => Some(error),
            StoreError::Migration { source, .. } => source
                .as_deref()
                .map(|error| error as &(dyn Error + 'static)),
            StoreError::Api(error) => Some(error),
            StoreError::ClaimConflict(conflict) => Some(&conflict.error),
            StoreError::Closed
            | StoreError::Panicked
            | StoreError::Invalid(_)
            | StoreError::JobNotRunning(_)
            | StoreError::AttemptNotRunning(_) => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        StoreError::Sqlite(error)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(error: std::io::Error) -> Self {
        StoreError::Io(error)
    }
}

impl From<ApiError> for StoreError {
    fn from(error: ApiError) -> Self {
        StoreError::Api(error)
    }
}

/// Carry a store error through a closure that returns `rusqlite::Result`, so that the transaction rolls back.
fn embed(error: StoreError) -> rusqlite::Error {
    match error {
        StoreError::Sqlite(inner) => inner,
        other => rusqlite::Error::ToSqlConversionFailure(Box::new(other)),
    }
}

/// Undo `embed` after the closure ran on a database thread.
fn unembed(error: StoreError) -> StoreError {
    match error {
        StoreError::Sqlite(rusqlite::Error::ToSqlConversionFailure(inner)) => {
            match inner.downcast::<StoreError>() {
                Ok(store_error) => *store_error,
                Err(other) => StoreError::Sqlite(rusqlite::Error::ToSqlConversionFailure(other)),
            }
        }
        other => other,
    }
}

/// Run `f` on a reader connection. The store errors of `f` come back as they are.
pub(crate) async fn read<T: Send + 'static>(
    db: &Database,
    f: impl FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    db.read(move |connection| f(connection).map_err(embed))
        .await
        .map_err(unembed)
}

/// Run `f` in one transaction on the writer connection. An error of `f` rolls the transaction back.
pub(crate) async fn write<T: Send + 'static>(
    db: &Database,
    f: impl FnOnce(&Transaction) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    db.write(move |transaction: &Transaction| f(transaction).map_err(embed))
        .await
        .map_err(unembed)
}

/// One SQLite value as the JSON value that Python reads from `sqlite3`. A BLOB reads as null: the store has none.
fn json_of(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => Number::from_f64(number).map_or(Value::Null, Value::Number),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
    }
}

/// The `dict(row)` of one result row.
pub(crate) fn row_map(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let names: Vec<String> = row.as_ref().column_names().map(str::to_owned).collect();
    let mut map = Row::new();
    for (index, name) in names.into_iter().enumerate() {
        map.insert(name, json_of(row.get_ref(index)?));
    }
    Ok(map)
}

/// Every row of a query as a `Row`.
pub(crate) fn query_rows<P: Params>(
    connection: &Connection,
    sql: &str,
    params: P,
) -> rusqlite::Result<Vec<Row>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(params, row_map)?;
    rows.collect()
}

/// The first row of a query as a `Row`, or None.
pub(crate) fn query_row<P: Params>(
    connection: &Connection,
    sql: &str,
    params: P,
) -> rusqlite::Result<Option<Row>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query_map(params, row_map)?;
    rows.next().transpose()
}

/// The text of a column of a `Row`; an empty string when it is null or missing.
pub(crate) fn text_of<'a>(row: &'a Row, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The integer of a column of a `Row`.
pub(crate) fn int_of(row: &Row, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

/// The SQL parameter of an optional text.
pub(crate) fn sql_text(value: Option<&str>) -> SqlValue {
    value.map_or(SqlValue::Null, |text| SqlValue::Text(text.to_owned()))
}

/// The SQL parameter of an optional integer.
pub(crate) fn sql_int(value: Option<i64>) -> SqlValue {
    value.map_or(SqlValue::Null, SqlValue::Integer)
}

/// Python `repr` of a string, for the `{value!r}` parts of store messages.
pub(crate) fn repr_str(text: &str) -> String {
    schema_support::python_repr(&Value::String(text.to_owned()))
}

/// Python `repr` of a JSON value.
pub(crate) fn repr_value(value: &Value) -> String {
    schema_support::python_repr(value)
}

/// Python `str.isspace` for one character.
pub(crate) fn py_is_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// Python `str.strip()` without arguments.
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(py_is_space)
}

/// Python `str.splitlines()`.
pub(crate) fn py_splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        let breaks = matches!(
            character,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        let mut end_of_break = index + character.len_utf8();
        if character == '\r' && matches!(characters.peek(), Some((_, '\n'))) {
            characters.next();
            end_of_break += 1;
        }
        lines.push(&text[start..index]);
        start = end_of_break;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The longest prefix of `bytes` that is valid UTF-8 text, like `bytes.decode("utf-8", errors="ignore")` of a cut.
pub(crate) fn utf8_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Helpers of the store tests.

    use super::*;

    pub fn open(dir: &tempfile::TempDir) -> Database {
        Database::open(&dir.path().join("refract.db")).unwrap()
    }

    /// A database with the project `p` at `/p`.
    pub async fn db_with_project(dir: &tempfile::TempDir) -> Database {
        let db = open(dir);
        jobs::upsert_project(&db, "p", "/p").await.unwrap();
        db
    }

    /// A job of project `p` with the defaults of the Python store tests.
    pub fn job(job_id: &str) -> jobs::NewJob {
        jobs::NewJob {
            job_id: job_id.to_owned(),
            project_id: "p".to_owned(),
            agent: "advise".to_owned(),
            profile: "prof".to_owned(),
            prompt: "hello".to_owned(),
            plan_json: "{}".to_owned(),
            session: "s".to_owned(),
            ..jobs::NewJob::default()
        }
    }

    pub async fn add_job(db: &Database, job_id: &str) {
        jobs::create(db, job(job_id)).await.unwrap();
    }

    /// The three-phase plan of the Python board tests: phase 1, and phases 2 and 3 that depend on it.
    pub fn plan_phases() -> Vec<Value> {
        vec![
            serde_json::json!({"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []}),
            serde_json::json!({"number": 2, "title": "API", "files": ["src/api.py"], "depends_on": [1]}),
            serde_json::json!({"number": 3, "title": "CLI", "files": ["src/cli.py"], "depends_on": [1]}),
        ]
    }

    /// The error code of an `OrchestrationError`; None for any other error.
    pub fn error_code(error: &StoreError) -> Option<ErrorCode> {
        error.api_error().map(|error| error.code)
    }

    /// Run SQL statements in one write transaction.
    pub async fn sql(db: &Database, statements: &'static str) {
        db.write(move |tx| tx.execute_batch(statements))
            .await
            .unwrap();
    }

    pub async fn count(db: &Database, query: &'static str) -> i64 {
        db.read(move |conn| conn.query_row(query, [], |row| row.get(0)))
            .await
            .unwrap()
    }

    /// A trigger that rejects every insert into `table`, like the Python tests.
    pub async fn reject_inserts(db: &Database, table: &'static str) {
        let statement = format!(
            "CREATE TRIGGER reject_{table} BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, '{table} rejected'); END"
        );
        db.write(move |tx| tx.execute_batch(&statement))
            .await
            .unwrap();
    }
}
