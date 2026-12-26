//! Plan boards with a revision check, phases, file claims, append-only posts, mentions, and checkpoint rows.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde_json::{Map, Value};

use super::board_claims::{
    ClaimConflict, claim_key, keys_overlap, normalize_claim, normalize_claim_value,
};
use super::board_schema::{BOARD_STATUSES, PHASE_STATUSES, POST_KINDS, REVIEW_STATUSES};
use super::board_views::{BoardView, CheckpointView, DebtView, PhaseView, PostView};
use super::schema_support::python_json_dumps;
use super::{
    Database, Row, StoreError, int_of, py_strip, query_row, query_rows, repr_str, repr_value,
    text_of,
};
use crate::config::utc_now;
use crate::models::ErrorCode;

pub const MAX_SLUG_LENGTH: usize = 64;
pub const MAX_POST_BYTES: usize = 64 * 1024;
const PHASE_FIELDS: [&str; 11] = [
    "base_checkpoint",
    "depends_on",
    "files",
    "impl_checkpoint",
    "impl_job",
    "quality_status",
    "review_job",
    "spec_status",
    "status",
    "summary",
    "title",
];
const REVIEW_STATUS_FIELDS: [&str; 2] = ["spec_status", "quality_status"];

static MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:phase:[1-9][0-9]{0,3}|job:[A-Za-z0-9-]{1,64}|role:[a-z0-9-]{1,32}|all)\z")
        .unwrap()
});

/// The values of the `StorePostKind` literal.
pub const POST_KIND_VALUES: [&str; 9] = POST_KINDS;
/// The values of the `BoardStatus` literal.
pub const BOARD_STATUS_VALUES: [&str; 3] = BOARD_STATUSES;

/// The input of `add_post` besides the board.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewPost {
    pub phase: Option<i64>,
    pub author_kind: String,
    pub author_job_id: Option<String>,
    pub kind: String,
    pub body: String,
    pub mentions: Vec<String>,
}

/// The filters of `list_posts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostQuery {
    pub phase: Option<i64>,
    pub after: i64,
    pub limit: i64,
    /// Only posts that mention one of these targets. An empty list matches no post.
    pub mention_targets: Option<Vec<String>>,
    pub kind: Option<String>,
}

impl Default for PostQuery {
    fn default() -> Self {
        PostQuery {
            phase: None,
            after: 0,
            limit: 50,
            mention_targets: None,
            kind: None,
        }
    }
}

/// The input of `context_posts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextQuery {
    pub phase: i64,
    pub depends_on: Vec<i64>,
    pub targets: Vec<String>,
    pub after: i64,
    pub limit: i64,
}

/// The input of `add_checkpoint` besides the board.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewCheckpoint {
    pub phase: Option<i64>,
    pub label: String,
    pub manifest_sha: String,
    pub files: i64,
    pub bytes: i64,
}

fn invalid(message: impl Into<String>, next_action: &str) -> StoreError {
    StoreError::invalid(message, next_action)
}

fn stale(revision: i64) -> StoreError {
    StoreError::coded(
        ErrorCode::InvalidState,
        format!("Board revision is {revision}, not the expected revision."),
        "Read the board again with board_read, then repeat the write with its revision.",
    )
}

fn opt_text(row: &Row, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn json_error(error: serde_json::Error) -> StoreError {
    StoreError::Invalid(error.to_string())
}

fn string_list(raw: &str) -> Result<Vec<String>, StoreError> {
    match serde_json::from_str::<Value>(raw).map_err(json_error)? {
        Value::Array(items) => Ok(items
            .into_iter()
            .map(|item| match item {
                Value::String(text) => text,
                other => repr_value(&other),
            })
            .collect()),
        _ => Err(StoreError::Invalid(
            "A stored list is not a JSON array.".to_owned(),
        )),
    }
}

fn phase_view(row: &Row) -> Result<PhaseView, StoreError> {
    let depends =
        match serde_json::from_str::<Value>(text_of(row, "depends_json")).map_err(json_error)? {
            Value::Array(items) => items.iter().filter_map(Value::as_i64).collect(),
            _ => Vec::new(),
        };
    Ok(PhaseView {
        number: int_of(row, "number").unwrap_or(0),
        title: text_of(row, "title").to_owned(),
        status: text_of(row, "status").to_owned(),
        files: string_list(text_of(row, "files_json"))?,
        depends_on: depends,
        base_checkpoint: opt_text(row, "base_checkpoint"),
        impl_checkpoint: opt_text(row, "impl_checkpoint"),
        impl_job: opt_text(row, "impl_job"),
        review_job: opt_text(row, "review_job"),
        updated_at: text_of(row, "updated_at").to_owned(),
        summary: opt_text(row, "summary"),
        spec_status: opt_text(row, "spec_status"),
        quality_status: opt_text(row, "quality_status"),
    })
}

fn board_view(conn: &Connection, row: &Row) -> Result<BoardView, StoreError> {
    let board_id = text_of(row, "id");
    let phases = query_rows(
        conn,
        "SELECT * FROM phases WHERE board_id=?1 ORDER BY number",
        [board_id],
    )?
    .iter()
    .map(phase_view)
    .collect::<Result<Vec<_>, _>>()?;
    let mut claims: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for item in query_rows(
        conn,
        "SELECT phase, path FROM claims WHERE board_id=?1 ORDER BY phase, path",
        [board_id],
    )? {
        claims
            .entry(int_of(&item, "phase").unwrap_or(0))
            .or_default()
            .push(text_of(&item, "path").to_owned());
    }
    let state =
        match serde_json::from_str::<Value>(text_of(row, "state_json")).map_err(json_error)? {
            Value::Object(state) => state,
            _ => Map::new(),
        };
    Ok(BoardView {
        id: board_id.to_owned(),
        project_id: text_of(row, "project_id").to_owned(),
        slug: text_of(row, "slug").to_owned(),
        status: text_of(row, "status").to_owned(),
        revision: int_of(row, "revision").unwrap_or(0),
        state,
        phases,
        claims,
        created_at: text_of(row, "created_at").to_owned(),
        updated_at: text_of(row, "updated_at").to_owned(),
    })
}

struct PhaseSpec {
    number: i64,
    title: String,
    files: Vec<String>,
    depends_on: Vec<Value>,
}

fn phase_specs(phases: &[Value]) -> Result<Vec<PhaseSpec>, StoreError> {
    let mut specs = Vec::new();
    let mut numbers = BTreeSet::new();
    for item in phases {
        let Some(item) = item.as_object() else {
            return Err(invalid(
                "Each phase must be an object.",
                "Pass phases as {number, title, files, depends_on}.",
            ));
        };
        let number = item
            .get("number")
            .and_then(|number| number.as_i64().filter(|_| !number.is_boolean()))
            .filter(|number| *number >= 1 && !numbers.contains(number));
        let Some(number) = number else {
            return Err(invalid(
                "Phase numbers must be distinct integers from 1.",
                "Number the phases 1, 2, 3, and so on.",
            ));
        };
        numbers.insert(number);
        let empty = Value::Array(Vec::new());
        let files = item.get("files").unwrap_or(&empty);
        let depends = item.get("depends_on").unwrap_or(&empty);
        let title = item
            .get("title")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        let (Value::String(title), Value::Array(files), Value::Array(depends)) =
            (title, files, depends)
        else {
            return Err(invalid(
                format!("Phase {number} has an invalid title, files, or depends_on."),
                "Pass a string title and two lists.",
            ));
        };
        let files = files
            .iter()
            .map(normalize_claim_value)
            .collect::<Result<Vec<_>, _>>()?;
        specs.push(PhaseSpec {
            number,
            title,
            files,
            depends_on: depends.clone(),
        });
    }
    for spec in &specs {
        for dependency in &spec.depends_on {
            let known = dependency
                .as_i64()
                .is_some_and(|number| numbers.contains(&number) && number != spec.number);
            if !known {
                return Err(invalid(
                    format!(
                        "Phase {} depends on an unknown phase {}.",
                        spec.number,
                        repr_value(dependency)
                    ),
                    "List only other phase numbers of this board in depends_on.",
                ));
            }
        }
    }
    Ok(specs)
}

fn valid_slug(slug: &str) -> bool {
    slug.len() <= MAX_SLUG_LENGTH
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn strings_json(items: &[String]) -> String {
    python_json_dumps(&Value::Array(
        items.iter().cloned().map(Value::String).collect(),
    ))
}

fn sql_of(value: &Value) -> Result<SqlValue, StoreError> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::Bool(flag) => Ok(SqlValue::Integer(i64::from(*flag))),
        Value::String(text) => Ok(SqlValue::Text(text.clone())),
        Value::Number(number) => Ok(number.as_i64().map_or_else(
            || SqlValue::Real(number.as_f64().unwrap_or(0.0)),
            SqlValue::Integer,
        )),
        other => Err(StoreError::Invalid(format!(
            "Error binding parameter: type '{}' is not supported",
            if other.is_array() { "list" } else { "dict" }
        ))),
    }
}

fn phase_numbers(conn: &Connection, board_id: &str) -> Result<BTreeSet<i64>, StoreError> {
    let mut statement = conn.prepare("SELECT number FROM phases WHERE board_id=?1")?;
    let rows = statement.query_map([board_id], |row| row.get::<_, i64>(0))?;
    Ok(rows.collect::<Result<BTreeSet<_>, _>>()?)
}

fn post_view(conn: &Connection, row: &Row) -> Result<PostView, StoreError> {
    let id = int_of(row, "id").unwrap_or(0);
    let mut statement =
        conn.prepare("SELECT target FROM mentions WHERE post_id=?1 ORDER BY target")?;
    let mentions = statement
        .query_map([id], |item| item.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PostView {
        id,
        board_id: text_of(row, "board_id").to_owned(),
        phase: int_of(row, "phase"),
        author_kind: text_of(row, "author_kind").to_owned(),
        author_job_id: opt_text(row, "author_job_id"),
        kind: text_of(row, "kind").to_owned(),
        body: text_of(row, "body").to_owned(),
        mentions,
        created_at: text_of(row, "created_at").to_owned(),
    })
}

fn checkpoint_view(row: &Row) -> Result<CheckpointView, StoreError> {
    Ok(CheckpointView {
        id: text_of(row, "id").to_owned(),
        board_id: text_of(row, "board_id").to_owned(),
        phase: int_of(row, "phase"),
        label: text_of(row, "label").to_owned(),
        manifest_sha: text_of(row, "manifest_sha").to_owned(),
        files: int_of(row, "files").unwrap_or(0),
        bytes: int_of(row, "bytes").unwrap_or(0),
        created_at: text_of(row, "created_at").to_owned(),
    })
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    fn found(conn: &Connection, board_id: &str) -> Result<BoardView, StoreError> {
        get_by_id(conn, board_id)?
            .ok_or_else(|| StoreError::Invalid("The board vanished during its write.".to_owned()))
    }

    pub fn create(
        conn: &Transaction,
        project_id: &str,
        slug: &str,
        phases: &[Value],
    ) -> Result<BoardView, StoreError> {
        if !valid_slug(slug) {
            return Err(invalid(
                "Board slug must be lowercase kebab-case, at most 64 characters.",
                "Pass the plan slug, such as swarm-board.",
            ));
        }
        let specs = phase_specs(phases)?;
        let existing = conn
            .query_row(
                "SELECT 1 FROM boards WHERE project_id=?1 AND slug=?2",
                params![project_id, slug],
                |_| Ok(()),
            )
            .optional()?;
        if existing.is_some() {
            return Err(StoreError::coded(
                ErrorCode::InvalidState,
                format!("Board {} already exists in this project.", repr_str(slug)),
                "Read it with board_read, or pick another slug.",
            ));
        }
        let board_id = uuid::Uuid::new_v4().to_string();
        let now = utc_now();
        conn.execute(
            "INSERT INTO boards(id, project_id, slug, status, revision, state_json, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'ACTIVE', 1, '{}', ?4, ?5)",
            params![board_id, project_id, slug, now, now],
        )?;
        for spec in &specs {
            conn.execute(
                "INSERT INTO phases(board_id, number, title, files_json, depends_json, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    board_id,
                    spec.number,
                    spec.title,
                    strings_json(&spec.files),
                    python_json_dumps(&Value::Array(spec.depends_on.clone())),
                    now
                ],
            )?;
        }
        found(conn, &board_id)
    }

    pub fn get(
        conn: &Connection,
        project_id: &str,
        slug: &str,
    ) -> Result<Option<BoardView>, StoreError> {
        let row = query_row(
            conn,
            "SELECT * FROM boards WHERE project_id=?1 AND slug=?2",
            [project_id, slug],
        )?;
        row.map(|row| board_view(conn, &row)).transpose()
    }

    pub fn get_by_id(conn: &Connection, board_id: &str) -> Result<Option<BoardView>, StoreError> {
        let row = query_row(conn, "SELECT * FROM boards WHERE id=?1", [board_id])?;
        row.map(|row| board_view(conn, &row)).transpose()
    }

    pub fn list_boards(
        conn: &Connection,
        project_id: Option<&str>,
    ) -> Result<Vec<BoardView>, StoreError> {
        let rows = match project_id {
            None => query_rows(
                conn,
                "SELECT * FROM boards ORDER BY updated_at DESC, id",
                [],
            )?,
            Some(project_id) => query_rows(
                conn,
                "SELECT * FROM boards WHERE project_id=?1 ORDER BY updated_at DESC, id",
                [project_id],
            )?,
        };
        rows.iter().map(|row| board_view(conn, row)).collect()
    }

    fn bump(conn: &Connection, board_id: &str, expected_revision: i64) -> Result<(), StoreError> {
        let revision = conn
            .query_row(
                "SELECT revision FROM boards WHERE id=?1",
                [board_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        let Some(revision) = revision else {
            return Err(invalid(
                "Board does not exist.",
                "List boards with board_read.",
            ));
        };
        if revision != expected_revision {
            return Err(stale(revision));
        }
        conn.execute(
            "UPDATE boards SET revision=revision+1, updated_at=?1 WHERE id=?2",
            params![utc_now(), board_id],
        )?;
        Ok(())
    }

    pub fn write_state(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        status: Option<&str>,
        state: Option<&Value>,
    ) -> Result<BoardView, StoreError> {
        if let Some(status) = status
            && !BOARD_STATUS_VALUES.contains(&status)
        {
            return Err(invalid(
                format!("Board status {} is invalid.", repr_str(status)),
                "Use ACTIVE, BLOCKED, or DONE.",
            ));
        }
        if let Some(state) = state
            && !state.is_object()
        {
            return Err(invalid(
                "Board state must be an object.",
                "Pass state as a JSON object.",
            ));
        }
        bump(conn, board_id, expected_revision)?;
        if let Some(status) = status {
            conn.execute(
                "UPDATE boards SET status=?1 WHERE id=?2",
                params![status, board_id],
            )?;
        }
        if let Some(state) = state {
            conn.execute(
                "UPDATE boards SET state_json=?1 WHERE id=?2",
                params![python_json_dumps(state), board_id],
            )?;
        }
        found(conn, board_id)
    }

    /// Write the ID of an opened host job on its phase, with a new revision. A `worker` sets `impl_job`, or joins the
    /// state list `fix_jobs` while the phase is in review. `review` sets `review_job`. Another role writes nothing.
    pub fn bind_host_job(
        conn: &Transaction,
        board_id: &str,
        number: i64,
        role: &str,
        job_id: &str,
    ) -> Result<(), StoreError> {
        let column = match role {
            "worker" => "impl_job",
            "review" => "review_job",
            _ => return Ok(()),
        };
        let (status, state): (String, String) = conn.query_row(
            "SELECT p.status, b.state_json FROM phases p JOIN boards b ON b.id=p.board_id \
             WHERE p.board_id=?1 AND p.number=?2",
            params![board_id, number],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let now = utc_now();
        if role == "worker" && status == "reviewing" {
            let mut state: Value = serde_json::from_str(&state).map_err(json_error)?;
            let mut jobs = state["fix_jobs"].as_array().cloned().unwrap_or_default();
            jobs.push(Value::from(job_id));
            state["fix_jobs"] = Value::Array(jobs);
            conn.execute(
                "UPDATE boards SET state_json=?1 WHERE id=?2",
                params![python_json_dumps(&state), board_id],
            )?;
        } else {
            conn.execute(
                &format!(
                    "UPDATE phases SET {column}=?1, updated_at=?2 WHERE board_id=?3 AND number=?4"
                ),
                params![job_id, now, board_id, number],
            )?;
        }
        conn.execute(
            "UPDATE boards SET revision=revision+1, updated_at=?1 WHERE id=?2",
            params![now, board_id],
        )?;
        Ok(())
    }

    pub fn update_phase(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        number: i64,
        fields: &Map<String, Value>,
    ) -> Result<BoardView, StoreError> {
        let mut unknown: Vec<&str> = fields
            .keys()
            .map(String::as_str)
            .filter(|key| !PHASE_FIELDS.contains(key))
            .collect();
        if !unknown.is_empty() {
            unknown.sort_unstable();
            return Err(invalid(
                format!("Unknown phase fields: {}.", unknown.join(", ")),
                &format!("Use only {}.", PHASE_FIELDS.join(", ")),
            ));
        }
        if let Some(status) = fields.get("status")
            && !status
                .as_str()
                .is_some_and(|text| PHASE_STATUSES.contains(&text))
        {
            return Err(invalid(
                format!("Phase status {} is invalid.", repr_value(status)),
                &format!("Use one of {}.", PHASE_STATUSES.join(", ")),
            ));
        }
        for key in REVIEW_STATUS_FIELDS {
            if let Some(value) = fields.get(key).filter(|value| !value.is_null())
                && !value
                    .as_str()
                    .is_some_and(|text| REVIEW_STATUSES.contains(&text))
            {
                return Err(invalid(
                    format!("Phase {key} {} is invalid.", repr_value(value)),
                    &format!("Use one of {}, or null.", REVIEW_STATUSES.join(", ")),
                ));
            }
        }
        if let Some(summary) = fields.get("summary")
            && !summary.is_null()
            && !summary.is_string()
        {
            return Err(invalid(
                "Phase summary must be a string or null.",
                "Pass the summary as text.",
            ));
        }
        bump(conn, board_id, expected_revision)?;
        let exists = conn
            .query_row(
                "SELECT 1 FROM phases WHERE board_id=?1 AND number=?2",
                params![board_id, number],
                |_| Ok(()),
            )
            .optional()?;
        if exists.is_none() {
            return Err(invalid(
                format!("Phase {number} does not exist on this board."),
                "Pass a phase number from board_read.",
            ));
        }
        let mut columns: Vec<(String, SqlValue)> = Vec::new();
        for (key, value) in fields {
            match key.as_str() {
                "files" => {
                    let Value::Array(paths) = value else {
                        return Err(StoreError::Invalid(
                            "Phase files must be a list.".to_owned(),
                        ));
                    };
                    let normalized = paths
                        .iter()
                        .map(normalize_claim_value)
                        .collect::<Result<Vec<_>, _>>()?;
                    columns.push((
                        "files_json".to_owned(),
                        SqlValue::Text(strings_json(&normalized)),
                    ));
                }
                "depends_on" => {
                    let Value::Array(_) = value else {
                        return Err(StoreError::Invalid(
                            "Phase depends_on must be a list.".to_owned(),
                        ));
                    };
                    columns.push((
                        "depends_json".to_owned(),
                        SqlValue::Text(python_json_dumps(value)),
                    ));
                }
                _ => columns.push((key.clone(), sql_of(value)?)),
            }
        }
        columns.push(("updated_at".to_owned(), SqlValue::Text(utc_now())));
        let assignments = columns
            .iter()
            .map(|(column, _)| format!("{column}=?"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut values: Vec<SqlValue> = columns.into_iter().map(|(_, value)| value).collect();
        values.push(SqlValue::Text(board_id.to_owned()));
        values.push(SqlValue::Integer(number));
        conn.execute(
            &format!("UPDATE phases SET {assignments} WHERE board_id=? AND number=?"),
            params_from_iter(values),
        )?;
        found(conn, board_id)
    }

    pub fn list_debt(conn: &Connection, board_id: &str) -> Result<Vec<DebtView>, StoreError> {
        let rows = query_rows(
            conn,
            "SELECT * FROM board_debt WHERE board_id=?1 ORDER BY id",
            [board_id],
        )?;
        Ok(rows
            .iter()
            .map(|row| DebtView {
                id: int_of(row, "id").unwrap_or(0),
                board_id: text_of(row, "board_id").to_owned(),
                phase: int_of(row, "phase").unwrap_or(0),
                item: text_of(row, "item").to_owned(),
                owner: text_of(row, "owner").to_owned(),
                created_at: text_of(row, "created_at").to_owned(),
            })
            .collect())
    }

    pub fn add_debt(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        phase: i64,
        item: &str,
        owner: &str,
    ) -> Result<BoardView, StoreError> {
        for (name, value) in [("item", item), ("owner", owner)] {
            if py_strip(value).is_empty() {
                return Err(invalid(
                    format!("Debt {name} must not be empty."),
                    &format!("Pass a non-empty debt {name}."),
                ));
            }
        }
        bump(conn, board_id, expected_revision)?;
        if !phase_numbers(conn, board_id)?.contains(&phase) {
            return Err(invalid(
                format!("Phase {phase} does not exist on this board."),
                "Pass a phase number from board_read.",
            ));
        }
        conn.execute(
            "INSERT INTO board_debt(board_id, phase, item, owner, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![board_id, phase, item, owner, utc_now()],
        )?;
        found(conn, board_id)
    }

    pub fn remove_debt(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        debt_id: i64,
    ) -> Result<BoardView, StoreError> {
        bump(conn, board_id, expected_revision)?;
        let removed = conn.execute(
            "DELETE FROM board_debt WHERE id=?1 AND board_id=?2",
            params![debt_id, board_id],
        )?;
        if removed == 0 {
            return Err(invalid(
                format!("Debt row {debt_id} does not exist on this board."),
                "Pass a debt ID from board_read.",
            ));
        }
        found(conn, board_id)
    }

    /// Replace the claims of each listed phase in one transaction. Reject any overlap with another phase.
    pub fn set_claims(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        claims: &[(i64, Vec<String>)],
        casefold: bool,
    ) -> Result<BoardView, StoreError> {
        bump(conn, board_id, expected_revision)?;
        let numbers = phase_numbers(conn, board_id)?;
        let mut wanted: Vec<(i64, String, String)> = Vec::new();
        for (phase, paths) in claims {
            if !numbers.contains(phase) {
                return Err(invalid(
                    format!("Phase {phase} does not exist on this board."),
                    "Pass phase numbers from board_read.",
                ));
            }
            for path in paths {
                let normalized = normalize_claim(path)?;
                let key = claim_key(&normalized, casefold);
                wanted.push((*phase, normalized, key));
            }
        }
        let project: String = conn.query_row(
            "SELECT project_id FROM boards WHERE id=?1",
            [board_id],
            |row| row.get(0),
        )?;
        let existing = query_rows(
            conn,
            "SELECT c.board_id, c.phase, c.path, c.path_key FROM claims c JOIN boards b ON b.id=c.board_id WHERE b.project_id=?1",
            [project.as_str()],
        )?;
        let replaced: BTreeSet<i64> = claims.iter().map(|(phase, _)| *phase).collect();
        let held: Vec<(i64, String, String)> = existing
            .iter()
            .filter(|row| {
                !(text_of(row, "board_id") == board_id
                    && replaced.contains(&int_of(row, "phase").unwrap_or(0)))
            })
            .map(|row| {
                let path = text_of(row, "path").to_owned();
                let key = claim_key(&path, casefold);
                (int_of(row, "phase").unwrap_or(0), path, key)
            })
            .collect();
        for (index, (phase, path, key)) in wanted.iter().enumerate() {
            for (other_phase, other_path, other_key) in &held {
                if keys_overlap(key, other_key) {
                    return Err(StoreError::ClaimConflict(Box::new(ClaimConflict::new(
                        path,
                        *other_phase,
                        other_path,
                    ))));
                }
            }
            for (other_phase, other_path, other_key) in &wanted[..index] {
                if other_phase != phase && keys_overlap(key, other_key) {
                    return Err(StoreError::ClaimConflict(Box::new(ClaimConflict::new(
                        path,
                        *other_phase,
                        other_path,
                    ))));
                }
            }
        }
        for (phase, _) in claims {
            conn.execute(
                "DELETE FROM claims WHERE board_id=?1 AND phase=?2",
                params![board_id, phase],
            )?;
        }
        for (phase, path, key) in &wanted {
            conn.execute(
                "INSERT OR IGNORE INTO claims(board_id, phase, path, path_key) VALUES (?1, ?2, ?3, ?4)",
                params![board_id, phase, path, key],
            )?;
        }
        found(conn, board_id)
    }

    pub fn release_claims(
        conn: &Transaction,
        board_id: &str,
        expected_revision: i64,
        phase: i64,
    ) -> Result<BoardView, StoreError> {
        bump(conn, board_id, expected_revision)?;
        conn.execute(
            "DELETE FROM claims WHERE board_id=?1 AND phase=?2",
            params![board_id, phase],
        )?;
        found(conn, board_id)
    }

    /// Check each mention and return them without duplicates, in order.
    pub fn validate_mentions(
        conn: &Connection,
        board_id: &str,
        mentions: &[String],
    ) -> Result<Vec<String>, StoreError> {
        let numbers = phase_numbers(conn, board_id)?;
        let mut targets: Vec<String> = Vec::new();
        for target in mentions {
            if !MENTION.is_match(target) {
                return Err(invalid(
                    format!("Mention {} is invalid.", repr_str(target)),
                    "Use phase:<N>, job:<id>, role:<name>, or all.",
                ));
            }
            if let Some(number) = target.strip_prefix("phase:")
                && !number
                    .parse::<i64>()
                    .is_ok_and(|number| numbers.contains(&number))
            {
                return Err(invalid(
                    format!("Mention {} names an unknown phase.", repr_str(target)),
                    "Mention a phase number from board_read.",
                ));
            }
            if !targets.contains(target) {
                targets.push(target.clone());
            }
        }
        Ok(targets)
    }

    pub fn add_post(
        conn: &Transaction,
        board_id: &str,
        post: &NewPost,
    ) -> Result<PostView, StoreError> {
        if !POST_KIND_VALUES.contains(&post.kind.as_str()) {
            return Err(invalid(
                format!("Post kind {} is invalid.", repr_str(&post.kind)),
                &format!("Use one of {}.", POST_KIND_VALUES.join(", ")),
            ));
        }
        if py_strip(&post.body).is_empty() {
            return Err(invalid(
                "Post body must not be empty.",
                "Pass a non-empty body.",
            ));
        }
        let board = conn
            .query_row("SELECT 1 FROM boards WHERE id=?1", [board_id], |_| Ok(()))
            .optional()?;
        if board.is_none() {
            return Err(invalid(
                "Board does not exist.",
                "List boards with board_read.",
            ));
        }
        if let Some(phase) = post.phase
            && !phase_numbers(conn, board_id)?.contains(&phase)
        {
            return Err(invalid(
                format!("Phase {phase} does not exist on this board."),
                "Pass a phase number from board_read.",
            ));
        }
        let targets = validate_mentions(conn, board_id, &post.mentions)?;
        conn.execute(
            "INSERT INTO posts(board_id, phase, author_kind, author_job_id, kind, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                board_id,
                post.phase,
                post.author_kind,
                post.author_job_id,
                post.kind,
                post.body,
                utc_now()
            ],
        )?;
        let post_id = conn.last_insert_rowid();
        for target in &targets {
            conn.execute(
                "INSERT INTO mentions(post_id, target) VALUES (?1, ?2)",
                params![post_id, target],
            )?;
        }
        let row = query_row(conn, "SELECT * FROM posts WHERE id=?1", [post_id])?
            .ok_or_else(|| StoreError::Invalid("The post vanished during its write.".to_owned()))?;
        post_view(conn, &row)
    }

    fn marks(count: usize) -> String {
        vec!["?"; count].join(", ")
    }

    pub fn list_posts(
        conn: &Connection,
        board_id: &str,
        query: &PostQuery,
    ) -> Result<Vec<PostView>, StoreError> {
        let mut clauses = vec!["p.board_id=?".to_owned(), "p.id>?".to_owned()];
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(board_id.to_owned()),
            SqlValue::Integer(query.after),
        ];
        if let Some(phase) = query.phase {
            clauses.push("p.phase=?".to_owned());
            values.push(SqlValue::Integer(phase));
        }
        if let Some(kind) = &query.kind {
            clauses.push("p.kind=?".to_owned());
            values.push(SqlValue::Text(kind.clone()));
        }
        if let Some(targets) = &query.mention_targets {
            if targets.is_empty() {
                return Ok(Vec::new());
            }
            clauses.push(format!(
                "EXISTS (SELECT 1 FROM mentions m WHERE m.post_id=p.id AND m.target IN ({}))",
                marks(targets.len())
            ));
            values.extend(targets.iter().cloned().map(SqlValue::Text));
        }
        values.push(SqlValue::Integer(query.limit.clamp(1, 500)));
        let sql = format!(
            "SELECT p.* FROM posts p WHERE {} ORDER BY p.id LIMIT ?",
            clauses.join(" AND ")
        );
        let rows = query_rows(conn, &sql, params_from_iter(values))?;
        rows.iter().map(|row| post_view(conn, row)).collect()
    }

    /// The context pack of a worker in `phase`, oldest first, above post ID `after`.
    ///
    /// A post belongs to the pack when it is a `decision` of `phase` or of no phase, when it is the newest `result`
    /// of a phase in `depends_on`, or when it mentions one of `targets`.
    pub fn context_posts(
        conn: &Connection,
        board_id: &str,
        query: &ContextQuery,
    ) -> Result<Vec<PostView>, StoreError> {
        let mut clauses = vec!["(p.kind='decision' AND (p.phase IS NULL OR p.phase=?))".to_owned()];
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(board_id.to_owned()),
            SqlValue::Integer(query.after),
            SqlValue::Integer(query.phase),
        ];
        if !query.depends_on.is_empty() {
            clauses.push(format!(
                "(p.kind='result' AND p.phase IN ({}) AND p.id=(\
                 SELECT MAX(r.id) FROM posts r WHERE r.board_id=p.board_id AND r.kind='result' AND r.phase=p.phase))",
                marks(query.depends_on.len())
            ));
            values.extend(query.depends_on.iter().copied().map(SqlValue::Integer));
        }
        if !query.targets.is_empty() {
            clauses.push(format!(
                "EXISTS (SELECT 1 FROM mentions m WHERE m.post_id=p.id AND m.target IN ({}))",
                marks(query.targets.len())
            ));
            values.extend(query.targets.iter().cloned().map(SqlValue::Text));
        }
        values.push(SqlValue::Integer(query.limit.clamp(1, 500)));
        let sql = format!(
            "SELECT p.* FROM posts p WHERE p.board_id=? AND p.id>? AND ({}) ORDER BY p.id LIMIT ?",
            clauses.join(" OR ")
        );
        let rows = query_rows(conn, &sql, params_from_iter(values))?;
        rows.iter().map(|row| post_view(conn, row)).collect()
    }

    /// Posts of the project's boards that mention `target` above `after`, each with its board slug, and the newest post ID.
    ///
    /// With `after` None, return no posts, so a new reader starts at the newest post.
    pub fn project_mentions(
        conn: &Connection,
        project_id: &str,
        target: &str,
        after: Option<i64>,
        limit: i64,
    ) -> Result<(Vec<(String, PostView)>, i64), StoreError> {
        let newest: i64 = conn.query_row(
            "SELECT COALESCE(MAX(p.id), 0) FROM posts p JOIN boards b ON b.id=p.board_id WHERE b.project_id=?1",
            [project_id],
            |row| row.get(0),
        )?;
        let Some(after) = after else {
            return Ok((Vec::new(), newest));
        };
        let rows = query_rows(
            conn,
            "SELECT p.*, b.slug AS board_slug FROM posts p JOIN boards b ON b.id=p.board_id \
             WHERE b.project_id=?1 AND p.id>?2 AND EXISTS (SELECT 1 FROM mentions m WHERE m.post_id=p.id AND m.target=?3) \
             ORDER BY p.id LIMIT ?4",
            params![project_id, after, target, limit.clamp(1, 500)],
        )?;
        let mut posts = Vec::new();
        for row in &rows {
            posts.push((text_of(row, "board_slug").to_owned(), post_view(conn, row)?));
        }
        Ok((posts, newest))
    }

    pub fn last_post(
        conn: &Connection,
        board_id: &str,
        phase: Option<i64>,
        kind: &str,
    ) -> Result<Option<PostView>, StoreError> {
        let row = query_row(
            conn,
            "SELECT * FROM posts WHERE board_id=?1 AND phase IS ?2 AND kind=?3 ORDER BY id DESC LIMIT 1",
            params![board_id, phase, kind],
        )?;
        row.map(|row| post_view(conn, &row)).transpose()
    }

    pub fn mark_read(
        conn: &Transaction,
        board_id: &str,
        reader: &str,
        last_post_id: i64,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO board_reads(board_id, reader, last_post_id) VALUES (?1, ?2, ?3) \
             ON CONFLICT(board_id, reader) DO UPDATE SET last_post_id=MAX(last_post_id, excluded.last_post_id)",
            params![board_id, reader, last_post_id],
        )?;
        Ok(())
    }

    pub fn last_read(conn: &Connection, board_id: &str, reader: &str) -> Result<i64, StoreError> {
        let id = conn
            .query_row(
                "SELECT last_post_id FROM board_reads WHERE board_id=?1 AND reader=?2",
                params![board_id, reader],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        Ok(id.unwrap_or(0))
    }

    pub fn add_checkpoint(
        conn: &Transaction,
        board_id: &str,
        checkpoint: &NewCheckpoint,
    ) -> Result<CheckpointView, StoreError> {
        add_checkpoint_at(
            conn,
            board_id,
            checkpoint,
            &uuid::Uuid::new_v4().to_string(),
            &utc_now(),
        )
    }

    /// `add_checkpoint` with the ID and the time given, for a test that needs equal timestamps.
    pub(crate) fn add_checkpoint_at(
        conn: &Transaction,
        board_id: &str,
        checkpoint: &NewCheckpoint,
        checkpoint_id: &str,
        created_at: &str,
    ) -> Result<CheckpointView, StoreError> {
        conn.execute(
            "INSERT INTO checkpoints(id, board_id, phase, label, manifest_sha, files, bytes, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                checkpoint_id,
                board_id,
                checkpoint.phase,
                checkpoint.label,
                checkpoint.manifest_sha,
                checkpoint.files,
                checkpoint.bytes,
                created_at
            ],
        )?;
        let row = query_row(
            conn,
            "SELECT * FROM checkpoints WHERE id=?1",
            [checkpoint_id],
        )?
        .ok_or_else(|| {
            StoreError::Invalid("The checkpoint vanished during its write.".to_owned())
        })?;
        checkpoint_view(&row)
    }

    pub fn get_checkpoint(
        conn: &Connection,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointView>, StoreError> {
        let row = query_row(
            conn,
            "SELECT * FROM checkpoints WHERE id=?1",
            [checkpoint_id],
        )?;
        row.map(|row| checkpoint_view(&row)).transpose()
    }

    pub fn list_checkpoints(
        conn: &Connection,
        board_id: &str,
    ) -> Result<Vec<CheckpointView>, StoreError> {
        let rows = query_rows(
            conn,
            "SELECT * FROM checkpoints WHERE board_id=?1 ORDER BY created_at, rowid",
            [board_id],
        )?;
        rows.iter().map(checkpoint_view).collect()
    }
}

pub async fn create(
    db: &Database,
    project_id: &str,
    slug: &str,
    phases: Vec<Value>,
) -> Result<BoardView, StoreError> {
    let (project_id, slug) = (project_id.to_owned(), slug.to_owned());
    super::write(db, move |conn| {
        sync::create(conn, &project_id, &slug, &phases)
    })
    .await
}

pub async fn get(
    db: &Database,
    project_id: &str,
    slug: &str,
) -> Result<Option<BoardView>, StoreError> {
    let (project_id, slug) = (project_id.to_owned(), slug.to_owned());
    super::read(db, move |conn| sync::get(conn, &project_id, &slug)).await
}

pub async fn get_by_id(db: &Database, board_id: &str) -> Result<Option<BoardView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::get_by_id(conn, &board_id)).await
}

pub async fn list_boards(
    db: &Database,
    project_id: Option<&str>,
) -> Result<Vec<BoardView>, StoreError> {
    let project_id = project_id.map(str::to_owned);
    super::read(db, move |conn| {
        sync::list_boards(conn, project_id.as_deref())
    })
    .await
}

pub async fn write_state(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    status: Option<&str>,
    state: Option<Value>,
) -> Result<BoardView, StoreError> {
    let (board_id, status) = (board_id.to_owned(), status.map(str::to_owned));
    super::write(db, move |conn| {
        sync::write_state(
            conn,
            &board_id,
            expected_revision,
            status.as_deref(),
            state.as_ref(),
        )
    })
    .await
}

pub async fn update_phase(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    number: i64,
    fields: Map<String, Value>,
) -> Result<BoardView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| {
        sync::update_phase(conn, &board_id, expected_revision, number, &fields)
    })
    .await
}

pub async fn list_debt(db: &Database, board_id: &str) -> Result<Vec<DebtView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::list_debt(conn, &board_id)).await
}

pub async fn add_debt(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    phase: i64,
    item: &str,
    owner: &str,
) -> Result<BoardView, StoreError> {
    let (board_id, item, owner) = (board_id.to_owned(), item.to_owned(), owner.to_owned());
    super::write(db, move |conn| {
        sync::add_debt(conn, &board_id, expected_revision, phase, &item, &owner)
    })
    .await
}

pub async fn remove_debt(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    debt_id: i64,
) -> Result<BoardView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| {
        sync::remove_debt(conn, &board_id, expected_revision, debt_id)
    })
    .await
}

pub async fn set_claims(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    claims: Vec<(i64, Vec<String>)>,
    casefold: bool,
) -> Result<BoardView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| {
        sync::set_claims(conn, &board_id, expected_revision, &claims, casefold)
    })
    .await
}

pub async fn release_claims(
    db: &Database,
    board_id: &str,
    expected_revision: i64,
    phase: i64,
) -> Result<BoardView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| {
        sync::release_claims(conn, &board_id, expected_revision, phase)
    })
    .await
}

pub async fn validate_mentions(
    db: &Database,
    board_id: &str,
    mentions: Vec<String>,
) -> Result<Vec<String>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| {
        sync::validate_mentions(conn, &board_id, &mentions)
    })
    .await
}

pub async fn add_post(
    db: &Database,
    board_id: &str,
    post: NewPost,
) -> Result<PostView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| sync::add_post(conn, &board_id, &post)).await
}

pub async fn list_posts(
    db: &Database,
    board_id: &str,
    query: PostQuery,
) -> Result<Vec<PostView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::list_posts(conn, &board_id, &query)).await
}

pub async fn context_posts(
    db: &Database,
    board_id: &str,
    query: ContextQuery,
) -> Result<Vec<PostView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::context_posts(conn, &board_id, &query)).await
}

pub async fn project_mentions(
    db: &Database,
    project_id: &str,
    target: &str,
    after: Option<i64>,
    limit: i64,
) -> Result<(Vec<(String, PostView)>, i64), StoreError> {
    let (project_id, target) = (project_id.to_owned(), target.to_owned());
    super::read(db, move |conn| {
        sync::project_mentions(conn, &project_id, &target, after, limit)
    })
    .await
}

pub async fn last_post(
    db: &Database,
    board_id: &str,
    phase: Option<i64>,
    kind: &str,
) -> Result<Option<PostView>, StoreError> {
    let (board_id, kind) = (board_id.to_owned(), kind.to_owned());
    super::read(db, move |conn| {
        sync::last_post(conn, &board_id, phase, &kind)
    })
    .await
}

pub async fn mark_read(
    db: &Database,
    board_id: &str,
    reader: &str,
    last_post_id: i64,
) -> Result<(), StoreError> {
    let (board_id, reader) = (board_id.to_owned(), reader.to_owned());
    super::write(db, move |conn| {
        sync::mark_read(conn, &board_id, &reader, last_post_id)
    })
    .await
}

pub async fn last_read(db: &Database, board_id: &str, reader: &str) -> Result<i64, StoreError> {
    let (board_id, reader) = (board_id.to_owned(), reader.to_owned());
    super::read(db, move |conn| sync::last_read(conn, &board_id, &reader)).await
}

pub async fn add_checkpoint(
    db: &Database,
    board_id: &str,
    checkpoint: NewCheckpoint,
) -> Result<CheckpointView, StoreError> {
    let board_id = board_id.to_owned();
    super::write(db, move |conn| {
        sync::add_checkpoint(conn, &board_id, &checkpoint)
    })
    .await
}

pub async fn get_checkpoint(
    db: &Database,
    checkpoint_id: &str,
) -> Result<Option<CheckpointView>, StoreError> {
    let checkpoint_id = checkpoint_id.to_owned();
    super::read(db, move |conn| sync::get_checkpoint(conn, &checkpoint_id)).await
}

pub async fn list_checkpoints(
    db: &Database,
    board_id: &str,
) -> Result<Vec<CheckpointView>, StoreError> {
    let board_id = board_id.to_owned();
    super::read(db, move |conn| sync::list_checkpoints(conn, &board_id)).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::testing::{error_code, open};
    use super::*;

    fn plan() -> Vec<Value> {
        vec![
            json!({"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []}),
            json!({"number": 2, "title": "Tools", "files": ["src/tools/"], "depends_on": [1]}),
            json!({"number": 3, "title": "Docs", "files": ["README.md"], "depends_on": [2]}),
        ]
    }

    /// A database with the projects `p1` at /repo and `p2` at /other.
    async fn two_projects(dir: &tempfile::TempDir) -> Database {
        let db = open(dir);
        super::super::jobs::upsert_project(&db, "p1", "/repo")
            .await
            .unwrap();
        super::super::jobs::upsert_project(&db, "p2", "/other")
            .await
            .unwrap();
        db
    }

    fn fields(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn post(
        phase: Option<i64>,
        author_kind: &str,
        author_job_id: Option<&str>,
        kind: &str,
        body: &str,
        mentions: &[&str],
    ) -> NewPost {
        NewPost {
            phase,
            author_kind: author_kind.to_owned(),
            author_job_id: author_job_id.map(str::to_owned),
            kind: kind.to_owned(),
            body: body.to_owned(),
            mentions: mentions.iter().map(|item| (*item).to_owned()).collect(),
        }
    }

    fn note(phase: Option<i64>, kind: &str, mentions: &[&str]) -> NewPost {
        post(phase, "job", Some("job-1"), kind, "x", mentions)
    }

    fn claims(items: &[(i64, &[&str])]) -> Vec<(i64, Vec<String>)> {
        items
            .iter()
            .map(|(phase, paths)| {
                (
                    *phase,
                    paths.iter().map(|path| (*path).to_owned()).collect(),
                )
            })
            .collect()
    }

    fn paths(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn ids(posts: &[PostView]) -> Vec<i64> {
        posts.iter().map(|post| post.id).collect()
    }

    fn checkpoint(label: &str) -> NewCheckpoint {
        NewCheckpoint {
            phase: None,
            label: label.to_owned(),
            manifest_sha: "a".repeat(64),
            files: 1,
            bytes: 1,
        }
    }

    async fn revision(db: &Database, board_id: &str) -> i64 {
        db.board_by_id(board_id).await.unwrap().unwrap().revision
    }

    #[tokio::test]
    async fn create_reads_and_lists_a_board() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "swarm-board", plan()).await.unwrap();
        assert_eq!(
            (
                board.slug.as_str(),
                board.status.as_str(),
                board.revision,
                board.state.clone()
            ),
            ("swarm-board", "ACTIVE", 1, Map::new())
        );
        let view: Vec<_> = board
            .phases
            .iter()
            .map(|phase| {
                (
                    phase.number,
                    phase.title.as_str(),
                    phase.files.clone(),
                    phase.depends_on.clone(),
                    phase.status.as_str(),
                )
            })
            .collect();
        assert_eq!(
            view,
            [
                (1, "Store", paths(&["src/store.py"]), vec![], "todo"),
                (2, "Tools", paths(&["src/tools"]), vec![1], "todo"),
                (3, "Docs", paths(&["README.md"]), vec![2], "todo"),
            ]
        );
        assert_eq!(
            db.board("p1", "swarm-board").await.unwrap(),
            Some(board.clone())
        );
        assert_eq!(
            db.board_by_id(&board.id).await.unwrap(),
            Some(board.clone())
        );
        assert_eq!(db.board("p2", "swarm-board").await.unwrap(), None);
        assert_eq!(
            db.boards(Some("p1")).await.unwrap(),
            std::slice::from_ref(&board)
        );
        assert!(db.boards(Some("p2")).await.unwrap().is_empty());
        assert_eq!(db.boards(None).await.unwrap(), [board]);
    }

    #[tokio::test]
    async fn a_board_row_keeps_the_python_text_forms() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        db.write_board_state(
            &board.id,
            1,
            None,
            Some(json!({"b": 1, "a": [1, 2], "é": "ü"})),
        )
        .await
        .unwrap();
        let (state, files, depends, created): (String, String, String, String) = db
            .read(|c| {
                c.query_row(
                    "SELECT b.state_json, ph.files_json, ph.depends_json, b.created_at FROM boards b \
                     JOIN phases ph ON ph.board_id = b.id WHERE ph.number = 2",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(state, "{\"b\": 1, \"a\": [1, 2], \"\\u00e9\": \"\\u00fc\"}");
        assert_eq!(
            (files.as_str(), depends.as_str()),
            ("[\"src/tools\"]", "[1]")
        );
        assert_eq!(created.len(), 32, "{created}");
        assert!(created.ends_with("+00:00"));
    }

    #[tokio::test]
    async fn create_rejects_an_invalid_slug() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        for slug in ["Swarm", "a_b", "", "-x", &"x".repeat(65)] {
            let error = db.create_board("p1", slug, plan()).await.unwrap_err();
            assert_eq!(
                error_code(&error),
                Some(ErrorCode::InvalidRequest),
                "{slug:?}"
            );
        }
        assert!(db.create_board("p1", &"x".repeat(64), plan()).await.is_ok());
        assert!(db.create_board("p1", "a-1-b", plan()).await.is_ok());
    }

    #[tokio::test]
    async fn create_rejects_invalid_phases_and_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let cases = [
            ("duplicate", json!([{"number": 1}, {"number": 1}])),
            ("zero", json!([{"number": 0}])),
            (
                "unknown-dependency",
                json!([{"number": 1, "depends_on": [2]}]),
            ),
            ("self-dependency", json!([{"number": 1, "depends_on": [1]}])),
            ("parent", json!([{"number": 1, "files": ["../outside"]}])),
            ("absolute", json!([{"number": 1, "files": ["/abs/path"]}])),
        ];
        for (name, phases) in cases {
            let error = db
                .create_board("p1", "plan", phases.as_array().unwrap().clone())
                .await
                .unwrap_err();
            assert_eq!(
                error_code(&error),
                Some(ErrorCode::InvalidRequest),
                "{name}"
            );
            assert!(db.boards(None).await.unwrap().is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn create_rejects_a_duplicate_slug_in_the_same_project_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        db.create_board("p1", "plan", plan()).await.unwrap();
        let error = db.create_board("p1", "plan", plan()).await.unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidState));
        assert_eq!(
            db.create_board("p2", "plan", plan()).await.unwrap().slug,
            "plan"
        );
    }

    #[tokio::test]
    async fn state_writes_check_and_increment_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let updated = db
            .write_board_state(
                &board.id,
                1,
                Some("BLOCKED"),
                Some(json!({"next_action": "Answer"})),
            )
            .await
            .unwrap();
        assert_eq!((updated.revision, updated.status.as_str()), (2, "BLOCKED"));
        assert_eq!(updated.state, fields(json!({"next_action": "Answer"})));
        let error = db
            .write_board_state(&board.id, 1, Some("DONE"), None)
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidState));
        assert!(
            error
                .api_error()
                .unwrap()
                .next_action
                .contains("board_read")
        );
        let current = db.board_by_id(&board.id).await.unwrap().unwrap();
        assert_eq!((current.revision, current.status.as_str()), (2, "BLOCKED"));
        assert!(
            db.write_board_state(&board.id, 2, Some("PAUSED"), None)
                .await
                .is_err()
        );
        assert_eq!(revision(&db, &board.id).await, 2);
        // A write with no status keeps the status and the state.
        let kept = db
            .write_board_state(&board.id, 2, None, None)
            .await
            .unwrap();
        assert_eq!(
            (kept.revision, kept.status.as_str(), kept.state.len()),
            (3, "BLOCKED", 1)
        );
    }

    #[tokio::test]
    async fn update_phase_sets_fields_and_rejects_unknown_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let set = fields(
            json!({"status": "implementing", "impl_job": "job-1", "base_checkpoint": "cp-1"}),
        );
        let updated = db.update_phase(&board.id, 1, 1, set).await.unwrap();
        let phase = &updated.phases[0];
        assert_eq!(
            (
                phase.status.as_str(),
                phase.impl_job.as_deref(),
                phase.base_checkpoint.as_deref(),
                updated.revision
            ),
            ("implementing", Some("job-1"), Some("cp-1"), 2)
        );
        for bad in [json!({"status": "lost"}), json!({"owner": "me"})] {
            let error = db
                .update_phase(&board.id, 2, 1, fields(bad.clone()))
                .await
                .unwrap_err();
            assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest), "{bad}");
        }
        assert!(
            db.update_phase(&board.id, 2, 9, fields(json!({"status": "done"})))
                .await
                .is_err()
        );
        assert_eq!(revision(&db, &board.id).await, 2);
    }

    #[tokio::test]
    async fn update_phase_sets_the_summary_and_review_statuses() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        assert!(board.phases.iter().all(|phase| (
            &phase.summary,
            &phase.spec_status,
            &phase.quality_status
        ) == (&None, &None, &None)));
        let all = fields(
            json!({"status": "done", "summary": "Store landed", "spec_status": "PASS", "quality_status": "PASS_WITH_DEBT"}),
        );
        let board = db
            .update_phase(&board.id, board.revision, 1, all)
            .await
            .unwrap();
        assert_eq!(board.revision, 2);
        let (first, second) = (&board.phases[0], &board.phases[1]);
        assert_eq!(
            (
                first.status.as_str(),
                first.summary.as_deref(),
                first.spec_status.as_deref(),
                first.quality_status.as_deref()
            ),
            (
                "done",
                Some("Store landed"),
                Some("PASS"),
                Some("PASS_WITH_DEBT")
            )
        );
        assert_eq!(
            (&second.summary, &second.spec_status, &second.quality_status),
            (&None, &None, &None)
        );
        let again = fields(json!({"quality_status": "FAIL", "spec_status": null}));
        let board = db
            .update_phase(&board.id, board.revision, 1, again)
            .await
            .unwrap();
        let first = &board.phases[0];
        assert_eq!(
            (
                first.summary.as_deref(),
                first.spec_status.as_deref(),
                first.quality_status.as_deref()
            ),
            (Some("Store landed"), None, Some("FAIL"))
        );
        assert_eq!(db.board_by_id(&board.id).await.unwrap(), Some(board));
    }

    #[tokio::test]
    async fn update_phase_rejects_a_bad_summary_or_status() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let cases = [
            (
                json!({"spec_status": "pass"}),
                "spec_status 'pass' is invalid",
            ),
            (
                json!({"quality_status": "DONE"}),
                "quality_status 'DONE' is invalid",
            ),
            (json!({"spec_status": ""}), "spec_status '' is invalid"),
            (json!({"summary": 5}), "summary must be a string"),
            (json!({"summary": ["x"]}), "summary must be a string"),
        ];
        for (bad, message) in cases {
            let error = db
                .update_phase(&board.id, board.revision, 1, fields(bad.clone()))
                .await
                .unwrap_err();
            assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest), "{bad}");
            assert!(error.to_string().contains(message), "{bad}: {error}");
            assert_eq!(
                db.board_by_id(&board.id).await.unwrap(),
                Some(board.clone()),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn claims_reject_exact_prefix_and_other_board_overlaps_and_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let other = db
            .create_board("p1", "other", vec![json!({"number": 1})])
            .await
            .unwrap();
        let board = db
            .set_claims(
                &board.id,
                1,
                claims(&[(1, &["src/store.py"]), (2, &["src/tools"])]),
                false,
            )
            .await
            .unwrap();
        let expected: BTreeMap<i64, Vec<String>> =
            BTreeMap::from([(1, paths(&["src/store.py"])), (2, paths(&["src/tools"]))]);
        assert_eq!(board.claims, expected);
        let cases = [
            (
                board.id.clone(),
                board.revision,
                claims(&[(3, &["src/store.py"])]),
                Some(1),
            ),
            (
                board.id.clone(),
                board.revision,
                claims(&[(3, &["src"])]),
                None,
            ),
            (
                board.id.clone(),
                board.revision,
                claims(&[(3, &["src/tools/a.py"])]),
                Some(2),
            ),
            (
                other.id.clone(),
                other.revision,
                claims(&[(1, &["./src/tools/b.py"])]),
                Some(2),
            ),
            (
                board.id.clone(),
                board.revision,
                claims(&[(3, &["docs/a.md"]), (1, &["docs"])]),
                Some(3),
            ),
        ];
        for (index, (board_id, revision, request, phase)) in cases.into_iter().enumerate() {
            let error = db
                .set_claims(&board_id, revision, request, false)
                .await
                .unwrap_err();
            let StoreError::ClaimConflict(conflict) = &error else {
                panic!("case {index}: {error:?}");
            };
            assert_eq!(
                conflict.error.code,
                ErrorCode::InvalidRequest,
                "case {index}"
            );
            if let Some(phase) = phase {
                assert_eq!(conflict.phase, phase, "case {index}: {error}");
            }
        }
        let after = db.board_by_id(&board.id).await.unwrap().unwrap();
        assert_eq!(
            (after.claims, after.revision),
            (board.claims, board.revision)
        );
        assert_eq!(revision(&db, &other.id).await, other.revision);
    }

    #[tokio::test]
    async fn a_claim_conflict_names_the_path_the_phase_and_the_next_action() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let board = db
            .set_claims(&board.id, 1, claims(&[(1, &["src/store.py"])]), false)
            .await
            .unwrap();
        let error = db
            .set_claims(
                &board.id,
                board.revision,
                claims(&[(2, &["src/store.py/x"])]),
                false,
            )
            .await
            .unwrap_err();
        let StoreError::ClaimConflict(conflict) = &error else {
            panic!("{error:?}")
        };
        assert_eq!(
            (
                conflict.path.as_str(),
                conflict.other_path.as_str(),
                conflict.phase
            ),
            ("src/store.py/x", "src/store.py", 1)
        );
        assert_eq!(
            error.to_string(),
            "Claim 'src/store.py/x' overlaps 'src/store.py', which phase 1 claims."
        );
        assert_eq!(
            error.api_error().unwrap().next_action,
            "Run the overlapping phases one after the other, or claim disjoint paths."
        );
    }

    #[tokio::test]
    async fn claims_compare_whole_segments_and_case_when_casefold() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let board = db
            .set_claims(&board.id, 1, claims(&[(1, &["src/a"])]), false)
            .await
            .unwrap();
        let board = db
            .set_claims(
                &board.id,
                board.revision,
                claims(&[(2, &["src/ab.py", "SRC/A"])]),
                false,
            )
            .await
            .unwrap();
        assert_eq!(board.claims[&2], paths(&["SRC/A", "src/ab.py"]));
        let error = db
            .set_claims(
                &board.id,
                board.revision,
                claims(&[(3, &["Src/A/x.py"])]),
                true,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::ClaimConflict(_)), "{error:?}");
    }

    #[tokio::test]
    async fn set_claims_replaces_a_phase_and_release_frees_paths() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let board = db
            .set_claims(&board.id, 1, claims(&[(1, &["a.py"])]), false)
            .await
            .unwrap();
        let board = db
            .set_claims(&board.id, board.revision, claims(&[(1, &["b.py"])]), false)
            .await
            .unwrap();
        assert_eq!(board.claims, BTreeMap::from([(1, paths(&["b.py"]))]));
        let board = db
            .release_claims(&board.id, board.revision, 1)
            .await
            .unwrap();
        assert!(board.claims.is_empty());
        let board = db
            .set_claims(&board.id, board.revision, claims(&[(2, &["b.py"])]), false)
            .await
            .unwrap();
        assert_eq!(board.claims, BTreeMap::from([(2, paths(&["b.py"]))]));
        assert_eq!(board.revision, 5);
        let error = db
            .set_claims(&board.id, 1, claims(&[(2, &["c.py"])]), false)
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidState));
    }

    #[tokio::test]
    async fn posts_are_append_only_with_mentions_paging_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let first = db
            .add_post(
                &board.id,
                post(Some(1), "coordinator", None, "prompt", "Do it", &[]),
            )
            .await
            .unwrap();
        let second = db
            .add_post(
                &board.id,
                post(
                    Some(1),
                    "job",
                    Some("job-1"),
                    "message",
                    "Ping",
                    &["phase:2", "role:review", "phase:2"],
                ),
            )
            .await
            .unwrap();
        let third = db
            .add_post(
                &board.id,
                post(Some(2), "job", Some("job-2"), "note", "Note", &["all"]),
            )
            .await
            .unwrap();
        assert_eq!(second.mentions, paths(&["phase:2", "role:review"]));
        assert_eq!(
            ids(&db.posts(&board.id, PostQuery::default()).await.unwrap()),
            [first.id, second.id, third.id]
        );
        let paged = PostQuery {
            after: first.id,
            limit: 1,
            ..PostQuery::default()
        };
        assert_eq!(ids(&db.posts(&board.id, paged).await.unwrap()), [second.id]);
        let phase_two = PostQuery {
            phase: Some(2),
            ..PostQuery::default()
        };
        assert_eq!(
            ids(&db.posts(&board.id, phase_two).await.unwrap()),
            [third.id]
        );
        let targeted = PostQuery {
            mention_targets: Some(paths(&["phase:2", "all"])),
            ..PostQuery::default()
        };
        assert_eq!(
            ids(&db.posts(&board.id, targeted).await.unwrap()),
            [second.id, third.id]
        );
        let none = PostQuery {
            mention_targets: Some(Vec::new()),
            ..PostQuery::default()
        };
        assert!(db.posts(&board.id, none).await.unwrap().is_empty());
        let by_kind = PostQuery {
            kind: Some("note".to_owned()),
            ..PostQuery::default()
        };
        assert_eq!(
            ids(&db.posts(&board.id, by_kind).await.unwrap()),
            [third.id]
        );
        assert_eq!(
            db.last_post(&board.id, Some(1), "prompt").await.unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            db.last_post(&board.id, Some(2), "prompt").await.unwrap(),
            None
        );
        assert_eq!(first.author_job_id, None);
        assert_eq!(second.author_job_id.as_deref(), Some("job-1"));
        assert_eq!(third.phase, Some(2));
    }

    #[tokio::test]
    async fn last_post_matches_a_board_wide_post_by_a_missing_phase() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        db.add_post(&board.id, note(Some(1), "decision", &[]))
            .await
            .unwrap();
        let wide = db
            .add_post(&board.id, note(None, "decision", &[]))
            .await
            .unwrap();
        let newer = db
            .add_post(&board.id, note(None, "decision", &[]))
            .await
            .unwrap();
        assert_ne!(wide.id, newer.id);
        assert_eq!(
            db.last_post(&board.id, None, "decision").await.unwrap(),
            Some(newer)
        );
    }

    #[tokio::test]
    async fn add_post_rejects_invalid_input() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let cases: [(&str, NewPost, &str); 5] = [
            (
                "kind",
                NewPost {
                    kind: "chat".to_owned(),
                    ..note(Some(1), "note", &[])
                },
                "kind",
            ),
            (
                "body",
                NewPost {
                    body: "   ".to_owned(),
                    ..note(Some(1), "note", &[])
                },
                "empty",
            ),
            ("phase", note(Some(9), "note", &[]), "Phase 9"),
            (
                "phase mention",
                note(Some(1), "note", &["phase:9"]),
                "unknown phase",
            ),
            ("mention", note(Some(1), "note", &["user:bob"]), "invalid"),
        ];
        for (name, new, message) in cases {
            let error = db.add_post(&board.id, new).await.unwrap_err();
            assert_eq!(
                error_code(&error),
                Some(ErrorCode::InvalidRequest),
                "{name}"
            );
            assert!(error.to_string().contains(message), "{name}: {error}");
            assert!(
                db.posts(&board.id, PostQuery::default())
                    .await
                    .unwrap()
                    .is_empty(),
                "{name}"
            );
        }
        let error = db
            .add_post("missing", note(None, "note", &[]))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Board does not exist.");
    }

    #[tokio::test]
    async fn the_store_accepts_the_result_question_and_answer_post_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        for kind in ["result", "question", "answer"] {
            let stored = db
                .add_post(&board.id, post(Some(1), "job", None, kind, "x", &[]))
                .await
                .unwrap();
            assert_eq!(stored.kind, kind);
        }
    }

    #[tokio::test]
    async fn the_read_cursor_only_moves_forward() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        assert_eq!(db.last_read(&board.id, "job:1").await.unwrap(), 0);
        db.mark_read(&board.id, "job:1", 5).await.unwrap();
        db.mark_read(&board.id, "job:1", 3).await.unwrap();
        assert_eq!(db.last_read(&board.id, "job:1").await.unwrap(), 5);
        assert_eq!(db.last_read(&board.id, "job:2").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn checkpoint_rows_read_back_by_id_and_by_board() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let base = NewCheckpoint {
            phase: None,
            label: "base".to_owned(),
            manifest_sha: "a".repeat(64),
            files: 3,
            bytes: 10,
        };
        let accepted = NewCheckpoint {
            phase: Some(1),
            label: "accepted".to_owned(),
            manifest_sha: "b".repeat(64),
            files: 4,
            bytes: 12,
        };
        let base = db.add_checkpoint(&board.id, base).await.unwrap();
        let phase = db.add_checkpoint(&board.id, accepted).await.unwrap();
        assert_eq!(db.checkpoint(&base.id).await.unwrap(), Some(base.clone()));
        assert_eq!(db.checkpoint("missing").await.unwrap(), None);
        let listed: Vec<String> = db
            .checkpoints(&board.id)
            .await
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(listed, [base.id.clone(), phase.id.clone()]);
        assert_eq!(
            (phase.phase, phase.label.as_str(), phase.files, phase.bytes),
            (Some(1), "accepted", 4, 12)
        );
        assert_eq!(base.phase, None);
        assert_eq!(phase.id.len(), 36);
    }

    #[tokio::test]
    async fn checkpoints_keep_insert_order_when_timestamps_tie() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        // A coarse clock gives every row the same created_at, and the IDs sort in reverse insert order.
        let board_id = board.id.clone();
        let added: Vec<String> = super::super::write(&db, move |tx| {
            ["base", "candidate", "final"]
                .iter()
                .zip([
                    "00000000-0000-0000-0000-000000000003",
                    "00000000-0000-0000-0000-000000000002",
                    "00000000-0000-0000-0000-000000000001",
                ])
                .map(|(label, id)| {
                    sync::add_checkpoint_at(
                        tx,
                        &board_id,
                        &checkpoint(label),
                        id,
                        "2026-12-20T00:00:00+00:00",
                    )
                    .map(|view| view.id)
                })
                .collect()
        })
        .await
        .unwrap();
        let listed: Vec<String> = db
            .checkpoints(&board.id)
            .await
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(listed, added);
    }

    #[tokio::test]
    async fn debt_rows_list_in_id_order_and_each_write_bumps_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        assert!(db.debt(&board.id).await.unwrap().is_empty());
        let board = db
            .add_debt(&board.id, board.revision, 2, "Second phase", "user")
            .await
            .unwrap();
        assert_eq!(board.revision, 2);
        let board = db
            .add_debt(&board.id, board.revision, 1, "First phase", "coordinator")
            .await
            .unwrap();
        assert_eq!(board.revision, 3);
        let debt = db.debt(&board.id).await.unwrap();
        let view: Vec<(&str, i64, &str, &str)> = debt
            .iter()
            .map(|row| {
                (
                    row.board_id.as_str(),
                    row.phase,
                    row.item.as_str(),
                    row.owner.as_str(),
                )
            })
            .collect();
        assert_eq!(
            view,
            [
                (board.id.as_str(), 2, "Second phase", "user"),
                (board.id.as_str(), 1, "First phase", "coordinator")
            ]
        );
        assert!(debt[0].id < debt[1].id);
        assert!(debt.iter().all(|row| !row.created_at.is_empty()));
        let board = db
            .remove_debt(&board.id, board.revision, debt[0].id)
            .await
            .unwrap();
        assert_eq!(board.revision, 4);
        assert_eq!(db.debt(&board.id).await.unwrap(), [debt[1].clone()]);
        assert_eq!(db.board_by_id(&board.id).await.unwrap(), Some(board));
    }

    #[tokio::test]
    async fn debt_rows_belong_to_their_board() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let first = db.create_board("p1", "plan", plan()).await.unwrap();
        let second = db.create_board("p1", "other", plan()).await.unwrap();
        let first = db
            .add_debt(&first.id, first.revision, 1, "One", "user")
            .await
            .unwrap();
        let second = db
            .add_debt(&second.id, second.revision, 1, "Two", "user")
            .await
            .unwrap();
        let items = |rows: Vec<DebtView>| rows.into_iter().map(|row| row.item).collect::<Vec<_>>();
        assert_eq!(items(db.debt(&first.id).await.unwrap()), ["One"]);
        assert_eq!(items(db.debt(&second.id).await.unwrap()), ["Two"]);
        let foreign = db.debt(&second.id).await.unwrap()[0].id;
        let error = db
            .remove_debt(&first.id, first.revision, foreign)
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(db.debt(&second.id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn debt_writes_reject_a_stale_revision_and_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let added = db
            .add_debt(&board.id, board.revision, 1, "Keep", "user")
            .await
            .unwrap();
        let late = db
            .add_debt(&board.id, board.revision, 1, "Late", "user")
            .await
            .unwrap_err();
        assert_eq!(error_code(&late), Some(ErrorCode::InvalidState));
        let row = db.debt(&board.id).await.unwrap()[0].id;
        let late = db
            .remove_debt(&board.id, board.revision, row)
            .await
            .unwrap_err();
        assert_eq!(error_code(&late), Some(ErrorCode::InvalidState));
        let kept: Vec<String> = db
            .debt(&board.id)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.item)
            .collect();
        assert_eq!(kept, ["Keep"]);
        assert_eq!(revision(&db, &board.id).await, added.revision);
    }

    #[tokio::test]
    async fn add_debt_rejects_invalid_input_without_a_revision_bump() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let cases = [
            (9, "Debt", "user", "Phase 9"),
            (1, "  ", "user", "item"),
            (1, "Debt", "", "owner"),
        ];
        for (phase, item, owner, message) in cases {
            let error = db
                .add_debt(&board.id, board.revision, phase, item, owner)
                .await
                .unwrap_err();
            assert_eq!(
                error_code(&error),
                Some(ErrorCode::InvalidRequest),
                "{message}"
            );
            assert!(error.to_string().contains(message), "{message}: {error}");
            assert!(db.debt(&board.id).await.unwrap().is_empty());
            assert_eq!(revision(&db, &board.id).await, board.revision);
        }
    }

    #[tokio::test]
    async fn remove_debt_rejects_an_unknown_row_without_a_revision_bump() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let error = db
            .remove_debt(&board.id, board.revision, 99)
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), Some(ErrorCode::InvalidRequest));
        assert_eq!(revision(&db, &board.id).await, board.revision);
    }

    #[tokio::test]
    async fn the_context_pack_holds_decisions_the_newest_dependency_result_and_mentions() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let board = db.create_board("p1", "plan", plan()).await.unwrap();
        let add = |new: NewPost| db.add_post(&board.id, new);
        let wide = add(note(None, "decision", &[])).await.unwrap();
        let _one_only = add(note(Some(1), "decision", &[])).await.unwrap();
        let two = add(note(Some(2), "decision", &[])).await.unwrap();
        let _old_result = add(post(Some(1), "job", Some("r1a"), "result", "x", &[]))
            .await
            .unwrap();
        let new_result = add(post(Some(1), "job", Some("r1b"), "result", "x", &[]))
            .await
            .unwrap();
        let two_result = add(post(Some(2), "job", Some("r2"), "result", "x", &[]))
            .await
            .unwrap();
        let mention = add(note(Some(3), "note", &["role:worker"])).await.unwrap();
        let _plain = add(note(Some(3), "note", &[])).await.unwrap();
        let query = |phase: i64, depends_on: &[i64], targets: &[&str], after: i64, limit: i64| {
            ContextQuery {
                phase,
                depends_on: depends_on.to_vec(),
                targets: paths(targets),
                after,
                limit,
            }
        };

        let pack = db
            .context_posts(&board.id, query(3, &[2], &["role:worker"], 0, 50))
            .await
            .unwrap();
        assert_eq!(ids(&pack), [wide.id, two_result.id, mention.id]);
        let pack = db
            .context_posts(&board.id, query(2, &[1], &[], 0, 50))
            .await
            .unwrap();
        assert_eq!(ids(&pack), [wide.id, two.id, new_result.id]);
        let pack = db
            .context_posts(&board.id, query(2, &[1], &[], two.id, 50))
            .await
            .unwrap();
        assert_eq!(ids(&pack), [new_result.id]);
        let pack = db
            .context_posts(&board.id, query(2, &[1], &[], 0, 1))
            .await
            .unwrap();
        assert_eq!(ids(&pack), [wide.id]);
        let pack = db
            .context_posts(&board.id, query(3, &[], &[], 0, 50))
            .await
            .unwrap();
        assert_eq!(ids(&pack), [wide.id]);
    }

    #[tokio::test]
    async fn project_mentions_start_at_the_newest_post_and_cover_every_board_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let db = two_projects(&dir).await;
        let plan_board = db.create_board("p1", "plan", plan()).await.unwrap();
        let other_board = db.create_board("p1", "other", plan()).await.unwrap();
        let foreign = db.create_board("p2", "plan", plan()).await.unwrap();
        let first = db
            .add_post(&plan_board.id, note(Some(1), "note", &["role:review"]))
            .await
            .unwrap();
        db.add_post(&plan_board.id, note(Some(1), "note", &["role:worker"]))
            .await
            .unwrap();
        db.add_post(&foreign.id, note(Some(1), "note", &["role:review"]))
            .await
            .unwrap();
        let last = db
            .add_post(&other_board.id, note(None, "note", &["role:review", "all"]))
            .await
            .unwrap();

        let (posts, newest) = db
            .project_mentions("p1", "role:review", None, 10)
            .await
            .unwrap();
        assert_eq!((posts.len(), newest), (0, last.id));
        let (posts, newest) = db
            .project_mentions("p1", "role:review", Some(0), 10)
            .await
            .unwrap();
        let view: Vec<(&str, i64)> = posts
            .iter()
            .map(|(slug, post)| (slug.as_str(), post.id))
            .collect();
        assert_eq!(view, [("plan", first.id), ("other", last.id)]);
        assert_eq!(newest, last.id);
        let (posts, _) = db
            .project_mentions("p1", "role:review", Some(first.id), 10)
            .await
            .unwrap();
        assert_eq!(posts.len(), 1);
        let (posts, _) = db
            .project_mentions("p1", "role:review", Some(0), 1)
            .await
            .unwrap();
        assert_eq!(posts.len(), 1);
        let (posts, newest) = db
            .project_mentions("none", "role:review", Some(0), 10)
            .await
            .unwrap();
        assert_eq!((posts.len(), newest), (0, 0));
    }
}
