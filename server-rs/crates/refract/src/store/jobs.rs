//! Projects and jobs, compare-and-set transitions, one-transaction terminal writes, listings, retention.

use std::io;
use std::sync::LazyLock;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde_json::{Map, Value};

use super::attempts::{self, JobAttemptsEnd, Tokens};
use super::job_titles::{TITLE_COLUMNS, TITLE_JOINS, error_head, with_title};
use super::schema_support::python_json_dumps;
use super::sessions::{self, job_session_key};
use super::{
    Database, Row, StoreError, boards, health, int_of, py_strip, query_row, query_rows, questions,
    text_of,
};
use crate::config::utc_now;
use crate::models::TERMINAL_STATES;
use crate::runner::planning::dumps_unicode;

pub const EMPTY_REPLY: &str = "The job returned an empty reply.";
pub const DISMISSABLE_STATES: [&str; 3] = ["failed", "cancelled", "interrupted"];
pub const MAX_SEARCH_LENGTH: usize = 200;

fn terminal() -> Vec<&'static str> {
    let mut states: Vec<&'static str> =
        TERMINAL_STATES.iter().map(|state| state.as_str()).collect();
    states.sort_unstable();
    states
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(",")
}

fn terminal_sql() -> String {
    marks(terminal().len())
}

fn terminal_values() -> Vec<SqlValue> {
    terminal()
        .into_iter()
        .map(|state| SqlValue::Text(state.to_owned()))
        .collect()
}

fn latest(column: &str, extra: &str) -> String {
    format!(
        "SELECT a.{column} FROM attempts a WHERE a.job_id=j.id {extra} ORDER BY a.seq DESC LIMIT 1"
    )
}

static TARGET: LazyLock<String> =
    LazyLock::new(|| format!("COALESCE(({}), '')", latest("target", "")));
static EFFECTIVE_REASONING: LazyLock<String> =
    LazyLock::new(|| format!("COALESCE(({}), '')", latest("reasoning", "")));
static SEARCH_COLUMNS: LazyLock<Vec<String>> = LazyLock::new(|| {
    vec![
        "j.id".to_owned(),
        "COALESCE(p.root, '')".to_owned(),
        "j.state".to_owned(),
        "j.agent".to_owned(),
        "j.profile".to_owned(),
        TARGET.clone(),
        "j.session".to_owned(),
    ]
});
/// Model, duration, and token totals live on attempts; the job row reports them through these columns.
static DERIVED: LazyLock<String> = LazyLock::new(|| {
    let mut parts = vec![
        format!("{} AS target", *TARGET),
        format!("{} AS effective_reasoning", *EFFECTIVE_REASONING),
        format!("({}) AS model", latest("model", "")),
        format!("({}) AS steps", latest("steps", "")),
        "(SELECT SUM(a.duration_ms) FROM attempts a WHERE a.job_id=j.id) AS duration_ms".to_owned(),
    ];
    for column in [
        "tok_input",
        "tok_output",
        "tok_cache_read",
        "tok_cache_write",
    ] {
        parts.push(format!(
            "(SELECT SUM(a.{column}) FROM attempts a WHERE a.job_id=j.id) AS {column}"
        ));
    }
    for column in ["tok_context_used", "tok_context_window"] {
        parts.push(format!(
            "({}) AS {column}",
            latest(column, &format!("AND a.{column} IS NOT NULL"))
        ));
    }
    parts.join(", ")
});
static RECORD: LazyLock<String> = LazyLock::new(|| format!("SELECT j.*, {} FROM jobs j", *DERIVED));
static ACTIVE_OVERVIEW_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH active_jobs AS (\
         SELECT id, project_id, state, agent, profile, created_at, started_at, plan_json, board_id, phase, prompt \
         FROM jobs WHERE state = 'queued' \
         UNION ALL \
         SELECT id, project_id, state, agent, profile, created_at, started_at, plan_json, board_id, phase, prompt \
         FROM jobs WHERE state = 'running' \
         ) \
         SELECT j.id, j.state, j.agent, j.profile, COALESCE(p.root, '') AS project_root, \
         j.created_at, j.started_at, j.plan_json, \
         COALESCE(a.target, '') AS target, \
         COALESCE(a.reasoning, '') AS effective_reasoning, \
         a.seq AS attempt_seq, \
         a.started_at AS attempt_started_at, \
         a.steps AS steps, \
         {TITLE_COLUMNS} \
         FROM active_jobs j \
         LEFT JOIN projects p ON j.project_id = p.id\
         {TITLE_JOINS} \
         LEFT JOIN attempts a ON a.id = (\
          SELECT a2.id FROM attempts a2 WHERE a2.job_id = j.id ORDER BY a2.seq DESC LIMIT 1\
         ) \
         ORDER BY j.created_at, j.id"
    )
});
const RECENT_FAILURES_COUNT_SQL: &str = "SELECT COUNT(*) FROM jobs \
     WHERE state = 'failed' AND dismissed = 0 AND COALESCE(finished_at, updated_at) >= ?1";
static RECENT_FAILURES_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT j.id, j.agent, {} AS target, j.failure_kind, \
         COALESCE(j.finished_at, j.updated_at) AS finished_at, \
         COALESCE(p.root, '') AS project_root, j.error, \
         {TITLE_COLUMNS} \
         FROM jobs j \
         LEFT JOIN projects p ON j.project_id = p.id\
         {TITLE_JOINS} \
         WHERE j.state = 'failed' AND j.dismissed = 0 AND COALESCE(j.finished_at, j.updated_at) >= ?1 \
         ORDER BY COALESCE(j.finished_at, j.updated_at) DESC, j.id DESC \
         LIMIT ?2",
        *TARGET
    )
});

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Python `base64.urlsafe_b64encode` of `data`.
fn urlsafe_b64encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(
                    BASE64[(value >> (18 - 6 * index) & 63) as usize],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Python `base64.urlsafe_b64decode`: characters outside the alphabet are skipped and the padding must be complete.
fn urlsafe_b64decode(text: &str) -> Option<Vec<u8>> {
    let mut values = Vec::new();
    let mut padding = 0;
    for byte in text.bytes() {
        let byte = match byte {
            b'+' => b'-',
            b'/' => b'_',
            other => other,
        };
        if byte == b'=' {
            padding += 1;
        } else if let Some(index) = BASE64.iter().position(|candidate| *candidate == byte) {
            if padding > 0 {
                // Data after padding: Python restarts a group; treat the input as malformed.
                return None;
            }
            values.push(index as u32);
        }
    }
    let rest = values.len() % 4;
    if rest == 1 || padding < (4 - rest) % 4 {
        return None;
    }
    let mut out = Vec::new();
    for group in values.chunks(4) {
        let value = group
            .iter()
            .enumerate()
            .fold(0u32, |acc, (index, six)| acc | six << (18 - 6 * index));
        for index in 0..group.len().saturating_sub(1) {
            out.push((value >> (16 - 8 * index)) as u8);
        }
    }
    Some(out)
}

pub fn encode_cursor(created_at: &str, job_id: &str) -> String {
    let raw = python_json_dumps(&Value::Array(vec![
        Value::from(created_at),
        Value::from(job_id),
    ]));
    urlsafe_b64encode(raw.as_bytes())
}

pub fn decode_cursor(cursor: &str) -> Result<(String, String), StoreError> {
    let bad = || StoreError::Invalid("Invalid cursor".to_owned());
    if !cursor.is_ascii() {
        return Err(bad());
    }
    let raw = urlsafe_b64decode(cursor).ok_or_else(bad)?;
    let text = String::from_utf8(raw).map_err(|_| bad())?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(items)) if items.len() == 2 => {
            match (items[0].as_str(), items[1].as_str()) {
                (Some(created_at), Some(job_id)) => Ok((created_at.to_owned(), job_id.to_owned())),
                _ => Err(bad()),
            }
        }
        _ => Err(bad()),
    }
}

/// The jobs that `prune` removed: the IDs that lost their content and the IDs that lost their row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pruned {
    pub content: Vec<String>,
    pub rows: Vec<String>,
}

/// The input of `create`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewJob {
    pub job_id: String,
    pub project_id: String,
    pub agent: String,
    pub profile: String,
    pub prompt: String,
    pub plan_json: String,
    pub session: String,
    pub fresh: bool,
    pub from_job: String,
    pub target_pin: String,
    pub board_id: Option<String>,
    pub phase: Option<i64>,
    pub session_key: Option<String>,
}

/// The input of `create_host`: a host job is `running` from the start and has no process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewHostJob {
    pub job_id: String,
    pub project_id: String,
    pub agent: String,
    pub profile: String,
    pub prompt: String,
    pub plan_json: String,
    pub session: String,
    pub board_id: String,
    pub phase: i64,
    /// `worker` or `review`. It also selects the phase row field that the open writes. Empty: the agent name decides,
    /// and no phase row changes.
    pub role: String,
}

/// The outcome that `finish` writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinishJob {
    pub result: String,
    pub error: String,
    pub failure_kind: Option<String>,
    pub target: String,
    pub model: String,
    pub duration_ms: Option<i64>,
    pub tokens: Tokens,
    pub attempts: Option<i64>,
    pub replay_safe: Option<bool>,
    /// Match a `queued` job and nothing else.
    pub queued_only: bool,
    pub next_target: String,
}

/// The counts of active jobs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveCounts {
    pub queued: i64,
    pub running: i64,
}

/// The filters of `summaries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryFilter {
    pub state: Option<String>,
    pub project_id: Option<String>,
    pub agent: Option<String>,
    pub target: Option<String>,
    pub q: Option<String>,
    pub cursor: Option<String>,
    pub limit: i64,
    pub project_ids: Option<Vec<String>>,
    pub show_dismissed: bool,
    pub excluded_project_ids: Option<Vec<String>>,
}

impl Default for SummaryFilter {
    fn default() -> Self {
        SummaryFilter {
            state: None,
            project_id: None,
            agent: None,
            target: None,
            q: None,
            cursor: None,
            limit: 100,
            project_ids: None,
            show_dismissed: false,
            excluded_project_ids: None,
        }
    }
}

/// The result text of a reply as a post body. Above the post limit it keeps the first part and ends with the job ID line.
fn result_body(job_id: &str, reply: &str) -> String {
    if py_strip(reply).is_empty() {
        return EMPTY_REPLY.to_owned();
    }
    questions::post_body(reply, &format!("\nFull result: job {job_id}"))
}

/// Add the `result` post of a succeeded board job inside the caller's transaction. A job without a board adds none.
fn post_result(conn: &Transaction, job_id: &str, reply: &str) -> Result<(), StoreError> {
    if let Some((board_id, phase)) = questions::sync::board_binding(conn, job_id)? {
        boards::sync::add_post(
            conn,
            &board_id,
            &boards::NewPost {
                phase: Some(phase),
                author_kind: "job".to_owned(),
                author_job_id: Some(job_id.to_owned()),
                kind: "result".to_owned(),
                body: result_body(job_id, reply),
                mentions: Vec::new(),
            },
        )?;
    }
    Ok(())
}

/// Put the model that the host resolved in the place of the alias, on the attempt and on the plan that `review_of` reads.
fn set_host_model(conn: &Transaction, job_id: &str, model: &str) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE attempts SET model=?1 WHERE job_id=?2",
        params![model, job_id],
    )?;
    let plan: String =
        conn.query_row("SELECT plan_json FROM jobs WHERE id=?1", [job_id], |row| {
            row.get(0)
        })?;
    if let Ok(mut plan) = serde_json::from_str::<Value>(&plan)
        && let Some(target) = plan.pointer_mut("/targets/0/model")
    {
        *target = Value::from(model);
        conn.execute(
            "UPDATE jobs SET plan_json=?1 WHERE id=?2",
            params![dumps_unicode(&plan), job_id],
        )?;
    }
    Ok(())
}

fn summary_row(row: Row) -> Row {
    let mut item = with_title(row);
    let dismissed = int_of(&item, "dismissed").unwrap_or(0) != 0;
    item.insert("dismissed".to_owned(), Value::Bool(dismissed));
    let host = text_of(&item, "owner") == "host";
    item.shift_remove("owner");
    item.insert("host".to_owned(), Value::Bool(host));
    item
}

fn removed(remove: &mut dyn FnMut(&str) -> io::Result<()>, job_id: &str) -> bool {
    remove(job_id).is_ok()
}

fn record_of(conn: &Connection, job_id: &str) -> Result<Option<Row>, StoreError> {
    Ok(query_row(
        conn,
        &format!("{} WHERE j.id=?1", *RECORD),
        [job_id],
    )?)
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    pub fn upsert_project(
        conn: &Transaction,
        project_id: &str,
        root: &str,
    ) -> Result<Row, StoreError> {
        let existing = conn
            .query_row(
                "SELECT id, created_at FROM projects WHERE root=?1",
                [root],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let (resolved_id, created_at) =
            existing.unwrap_or_else(|| (project_id.to_owned(), utc_now()));
        conn.execute(
            "INSERT INTO projects(id, root, created_at) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET root=excluded.root",
            params![resolved_id, root, created_at],
        )?;
        let mut project = Row::new();
        project.insert("id".into(), Value::from(resolved_id));
        project.insert("root".into(), Value::from(root));
        project.insert("created_at".into(), Value::from(created_at));
        Ok(project)
    }

    pub fn get_project(conn: &Connection, project_id: &str) -> Result<Option<Row>, StoreError> {
        Ok(query_row(
            conn,
            "SELECT * FROM projects WHERE id=?1",
            [project_id],
        )?)
    }

    pub fn list_projects(conn: &Connection) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(
            conn,
            "SELECT * FROM projects ORDER BY root",
            [],
        )?)
    }

    pub fn create(conn: &Transaction, job: &NewJob) -> Result<(), StoreError> {
        let now = utc_now();
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, target_pin, session, fresh, from_job, prompt, \
             state, plan_json, created_at, updated_at, board_id, phase, session_key) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued', ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                job.job_id,
                job.project_id,
                job.agent,
                job.profile,
                job.target_pin,
                job.session,
                i64::from(job.fresh),
                job.from_job,
                job.prompt,
                job.plan_json,
                now,
                now,
                job.board_id,
                job.phase,
                job.session_key
            ],
        )?;
        Ok(())
    }

    /// Insert a host job already `running`. It has no process, so `pgid` stays null.
    pub fn create_host(conn: &Transaction, job: &NewHostJob) -> Result<(), StoreError> {
        let now = utc_now();
        conn.execute(
            "INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, started_at, \
             updated_at, board_id, phase, owner, role) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7, ?8, ?9, ?10, ?11, ?12, 'host', \
             COALESCE(NULLIF(?13, ''), CASE WHEN ?3 IN ('worker', 'review') THEN ?3 END))",
            params![
                job.job_id,
                job.project_id,
                job.agent,
                job.profile,
                job.session,
                job.prompt,
                job.plan_json,
                now,
                now,
                now,
                job.board_id,
                job.phase,
                job.role
            ],
        )?;
        Ok(())
    }

    pub fn record(conn: &Connection, job_id: &str) -> Result<Option<Row>, StoreError> {
        record_of(conn, job_id)
    }

    /// Move a queued job to running; false when it is not queued.
    pub fn start(conn: &Transaction, job_id: &str) -> Result<bool, StoreError> {
        let now = utc_now();
        let changed = conn.execute(
            "UPDATE jobs SET state='running', error='', started_at=?1, updated_at=?2 WHERE id=?3 AND state='queued'",
            params![now, now, job_id],
        )?;
        Ok(changed == 1)
    }

    pub fn set_pgid(conn: &Transaction, job_id: &str, pgid: i64) -> Result<(), StoreError> {
        conn.execute("UPDATE jobs SET pgid=?1 WHERE id=?2", params![pgid, job_id])?;
        Ok(())
    }

    /// Set `dismissed` for a failed, cancelled, or interrupted job without altering `updated_at`.
    ///
    /// Returns `updated`, `unknown_job`, or `invalid_state`.
    pub fn set_dismissed(
        conn: &Transaction,
        job_id: &str,
        dismissed: bool,
    ) -> Result<&'static str, StoreError> {
        let updated = conn.execute(
            &format!(
                "UPDATE jobs SET dismissed = ? WHERE id = ? AND state IN ({})",
                marks(DISMISSABLE_STATES.len())
            ),
            params_from_iter(
                [
                    SqlValue::Integer(i64::from(dismissed)),
                    SqlValue::Text(job_id.to_owned()),
                ]
                .into_iter()
                .chain(
                    DISMISSABLE_STATES
                        .iter()
                        .map(|state| SqlValue::Text((*state).to_owned())),
                ),
            ),
        )?;
        if updated == 1 {
            return Ok("updated");
        }
        let row = query_row(conn, "SELECT state FROM jobs WHERE id = ?1", [job_id])?;
        Ok(if row.is_none() {
            "unknown_job"
        } else {
            "invalid_state"
        })
    }

    /// Compare-and-set a job to a terminal state. `queued_only` matches a `queued` job and nothing else.
    ///
    /// State, result, final attempt row, probe release, and sticky route commit in one transaction. A job that is
    /// already terminal or missing changes nothing and the call returns false.
    pub fn finish(
        conn: &Transaction,
        job_id: &str,
        state: &str,
        finish: &FinishJob,
    ) -> Result<bool, StoreError> {
        let now = utc_now();
        let states = if finish.queued_only {
            "'queued'"
        } else {
            "'queued', 'running'"
        };
        let changed = conn.execute(
            &format!(
                "UPDATE jobs SET state=?1, result=?2, error=?3, failure_kind=?4, next_target=?5, finished_at=?6, updated_at=?7 \
                 WHERE id=?8 AND state IN ({states})"
            ),
            params![
                state,
                finish.result,
                finish.error,
                finish.failure_kind,
                finish.next_target,
                now,
                now,
                job_id
            ],
        )? == 1;
        if !changed {
            return Ok(false);
        }
        questions::sync::expire_open(conn, job_id)?;
        attempts::sync::finish_job_attempts(
            conn,
            job_id,
            state,
            &JobAttemptsEnd {
                target: finish.target.clone(),
                failure_kind: finish.failure_kind.clone(),
                model: finish.model.clone(),
                duration_ms: finish.duration_ms,
                tokens: finish.tokens,
                attempts: finish.attempts,
                replay_safe: finish.replay_safe,
            },
        )?;
        health::release_job_probes(conn, job_id)?;
        if state == "succeeded" {
            post_result(conn, job_id, &finish.result)?;
            if let Some(row) = record_of(conn, job_id)?
                && !text_of(&row, "target").is_empty()
            {
                sessions::sync::set_sticky_target(
                    conn,
                    text_of(&row, "project_id"),
                    &job_session_key(&row),
                    text_of(&row, "agent"),
                    text_of(&row, "target"),
                )?;
            }
        }
        Ok(true)
    }

    /// Compare-and-set a running host job to a terminal state. Close and lease expiry both use this one write.
    ///
    /// The state, the result, the running attempt, the open questions, and a succeeded job's `result` post change in one
    /// transaction. A job that is not a running host job changes nothing and the call returns false. Unlike `finish`,
    /// it sets no sticky target.
    pub fn finish_host(
        conn: &Transaction,
        job_id: &str,
        state: &str,
        result: &str,
        error: &str,
        model: &str,
    ) -> Result<bool, StoreError> {
        let now = utc_now();
        let changed = conn.execute(
            "UPDATE jobs SET state=?1, result=?2, error=?3, finished_at=?4, updated_at=?5 \
             WHERE id=?6 AND owner='host' AND state='running'",
            params![state, result, error, now, now, job_id],
        )? == 1;
        if changed {
            if !model.is_empty() {
                set_host_model(conn, job_id, model)?;
            }
            questions::sync::expire_open(conn, job_id)?;
            attempts::sync::close_running(conn, job_id, state)?;
            if state == "succeeded" {
                post_result(conn, job_id, result)?;
            }
        }
        Ok(changed)
    }

    /// Mark every running job interrupted and return the rows as they were.
    pub fn interrupt_running(conn: &Transaction) -> Result<Vec<Row>, StoreError> {
        let rows = query_rows(
            conn,
            &format!("{} WHERE j.state='running' ORDER BY j.created_at", *RECORD),
            [],
        )?;
        let now = utc_now();
        questions::sync::expire_all_open(conn)?;
        for row in &rows {
            let id = text_of(row, "id");
            let changed = conn.execute(
                "UPDATE jobs SET state='interrupted', updated_at=?1, finished_at=?2 WHERE id=?3 AND state='running'",
                params![now, now, id],
            )?;
            if changed > 0 {
                attempts::sync::close_running(conn, id, "interrupted")?;
            }
        }
        Ok(rows)
    }

    /// The queued jobs as `(job ID, project ID)` pairs, oldest first.
    pub fn queued(conn: &Connection) -> Result<Vec<(String, String)>, StoreError> {
        let mut statement = conn.prepare(
            "SELECT id, project_id FROM jobs WHERE state='queued' ORDER BY created_at, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn active_counts(conn: &Connection) -> Result<ActiveCounts, StoreError> {
        let mut statement = conn.prepare(
            "SELECT state, COUNT(*) FROM jobs WHERE state IN ('queued', 'running') GROUP BY state",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut counts = ActiveCounts::default();
        for row in rows {
            let (state, count) = row?;
            if state == "queued" {
                counts.queued = count;
            } else {
                counts.running = count;
            }
        }
        Ok(counts)
    }

    /// Running jobs ordered by start time then id, capped at `limit`.
    pub fn live(conn: &Connection, limit: i64) -> Result<Vec<Row>, StoreError> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT j.id, j.state, j.agent, j.profile, {} AS target, ({}) AS model, \
             COALESCE(p.root, '') AS project_root, j.started_at, j.updated_at, ({}) AS steps, j.events_committed \
             FROM jobs j LEFT JOIN projects p ON j.project_id = p.id \
             WHERE j.state = 'running' \
             ORDER BY j.started_at ASC, j.id ASC LIMIT ?1",
            *TARGET,
            latest("model", ""),
            latest("steps", "")
        );
        Ok(query_rows(conn, &sql, [limit])?)
    }

    pub fn active_overview(conn: &Connection) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(conn, &ACTIVE_OVERVIEW_SQL, [])?
            .into_iter()
            .map(with_title)
            .collect())
    }

    pub fn recent_failures(
        conn: &Connection,
        since: &str,
        limit: i64,
    ) -> Result<(i64, Vec<Row>), StoreError> {
        let total: i64 = conn.query_row(RECENT_FAILURES_COUNT_SQL, [since], |row| row.get(0))?;
        let rows = query_rows(conn, &RECENT_FAILURES_SQL, params![since, limit])?;
        let failures = rows
            .into_iter()
            .map(|row| {
                let mut item = with_title(row);
                let error = item.shift_remove("error");
                let head = error_head(error.as_ref().and_then(Value::as_str));
                item.insert(
                    "error_head".to_owned(),
                    head.map_or(Value::Null, Value::String),
                );
                item
            })
            .collect();
        Ok((total, failures))
    }

    pub fn for_project(conn: &Connection, project_id: &str) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(
            conn,
            &format!(
                "{} WHERE j.project_id=?1 ORDER BY j.created_at DESC",
                *RECORD
            ),
            [project_id],
        )?)
    }

    /// Active records, the newest terminal records, and the count of older terminal jobs.
    pub fn overview(
        conn: &Connection,
        project_id: &str,
        recent_limit: i64,
    ) -> Result<(Vec<Row>, Vec<Row>, i64), StoreError> {
        let marks = terminal_sql();
        let project = || SqlValue::Text(project_id.to_owned());
        let active = query_rows(
            conn,
            &format!(
                "{} WHERE j.project_id=? AND j.state NOT IN ({marks}) ORDER BY j.created_at DESC",
                *RECORD
            ),
            params_from_iter(std::iter::once(project()).chain(terminal_values())),
        )?;
        let recent = query_rows(
            conn,
            &format!(
                "{} WHERE j.project_id=? AND j.state IN ({marks}) ORDER BY j.updated_at DESC, j.id DESC LIMIT ?",
                *RECORD
            ),
            params_from_iter(
                std::iter::once(project())
                    .chain(terminal_values())
                    .chain(std::iter::once(SqlValue::Integer(recent_limit))),
            ),
        )?;
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM jobs WHERE project_id=? AND state IN ({marks})"),
            params_from_iter(std::iter::once(project()).chain(terminal_values())),
            |row| row.get(0),
        )?;
        let older = (total - recent.len() as i64).max(0);
        Ok((active, recent, older))
    }

    /// True when a job of the project is queued or running.
    pub fn checkout_active(conn: &Connection, project_id: &str) -> Result<bool, StoreError> {
        let row = query_row(
            conn,
            &format!(
                "SELECT 1 FROM jobs WHERE project_id=? AND state NOT IN ({}) LIMIT 1",
                terminal_sql()
            ),
            params_from_iter(
                std::iter::once(SqlValue::Text(project_id.to_owned())).chain(terminal_values()),
            ),
        )?;
        Ok(row.is_some())
    }

    pub fn summaries(
        conn: &Connection,
        filter: &SummaryFilter,
    ) -> Result<(Vec<Row>, Option<String>), StoreError> {
        let limit = filter.limit;
        if limit <= 0 || limit > 200 {
            return Err(StoreError::Invalid(
                "limit must be between 1 and 200".to_owned(),
            ));
        }
        if filter.project_id.is_some() && filter.project_ids.is_some() {
            return Err(StoreError::Invalid(
                "Cannot filter by both project and repo".to_owned(),
            ));
        }
        if let Some(q) = &filter.q
            && q.chars().count() > MAX_SEARCH_LENGTH
        {
            return Err(StoreError::Invalid(format!(
                "q must be at most {MAX_SEARCH_LENGTH} characters"
            )));
        }
        let decoded_cursor = match filter.cursor.as_deref() {
            Some(cursor) if !cursor.is_empty() => Some(decode_cursor(cursor)?),
            _ => None,
        };
        if let Some(ids) = &filter.project_ids
            && ids.is_empty()
        {
            return Ok((Vec::new(), None));
        }
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if !filter.show_dismissed {
            clauses.push("j.dismissed = 0".to_owned());
        }
        if let Some(excluded) = filter
            .excluded_project_ids
            .as_ref()
            .filter(|ids| !ids.is_empty())
        {
            let mut unique: Vec<&String> = Vec::new();
            for id in excluded {
                if !unique.contains(&id) {
                    unique.push(id);
                }
            }
            clauses.push(format!(
                "j.project_id NOT IN ({})",
                marks(unique.len()).replace(',', ", ")
            ));
            values.extend(unique.into_iter().map(|id| SqlValue::Text(id.clone())));
        }
        for (column, value) in [
            ("j.state", &filter.state),
            ("j.project_id", &filter.project_id),
            ("j.agent", &filter.agent),
            (TARGET.as_str(), &filter.target),
        ] {
            if let Some(value) = value {
                clauses.push(format!("{column} = ?"));
                values.push(SqlValue::Text(value.clone()));
            }
        }
        if let Some(ids) = &filter.project_ids {
            clauses.push(format!(
                "j.project_id IN ({})",
                marks(ids.len()).replace(',', ", ")
            ));
            values.extend(ids.iter().map(|id| SqlValue::Text(id.clone())));
        }
        if let Some(q) = filter.q.as_deref().filter(|q| !q.is_empty()) {
            let escaped = q
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("%{escaped}%");
            let like = SEARCH_COLUMNS
                .iter()
                .map(|column| format!("{column} LIKE ? ESCAPE '\\' COLLATE NOCASE"))
                .collect::<Vec<_>>()
                .join(" OR ");
            clauses.push(format!("({like})"));
            values.extend(
                SEARCH_COLUMNS
                    .iter()
                    .map(|_| SqlValue::Text(pattern.clone())),
            );
        }
        if let Some((created_at, cursor_id)) = decoded_cursor {
            clauses.push("(j.created_at < ? OR (j.created_at = ? AND j.id < ?))".to_owned());
            values.push(SqlValue::Text(created_at.clone()));
            values.push(SqlValue::Text(created_at));
            values.push(SqlValue::Text(cursor_id));
        }
        values.push(SqlValue::Integer(limit + 1));
        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT j.id, j.state, j.project_id, COALESCE(p.root, '') AS project_root, j.agent, j.profile, \
             {} AS target, {} AS effective_reasoning, \
             j.session, j.from_job, j.failure_kind, j.dismissed, j.created_at, j.updated_at, j.owner, \
             {TITLE_COLUMNS} \
             FROM jobs j LEFT JOIN projects p ON j.project_id = p.id{TITLE_JOINS}{where_clause} \
             ORDER BY j.created_at DESC, j.id DESC LIMIT ?",
            *TARGET, *EFFECTIVE_REASONING
        );
        let mut rows = query_rows(conn, &sql, params_from_iter(values))?;
        let has_more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        let next_cursor = match rows.last() {
            Some(last) if has_more => Some(encode_cursor(
                text_of(last, "created_at"),
                text_of(last, "id"),
            )),
            _ => None,
        };
        Ok((rows.into_iter().map(summary_row).collect(), next_cursor))
    }

    pub fn filter_options(conn: &Connection) -> Result<Row, StoreError> {
        let column = |sql: &str| -> Result<Vec<Value>, StoreError> {
            let mut statement = conn.prepare(sql)?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .map(Value::from)
                .collect())
        };
        let projects = query_rows(
            conn,
            "SELECT DISTINCT p.id, p.root FROM jobs j JOIN projects p ON j.project_id = p.id ORDER BY p.root, p.id",
            [],
        )?
        .into_iter()
        .map(|row| {
            let mut item = Map::new();
            item.insert("id".to_owned(), row.get("id").cloned().unwrap_or(Value::Null));
            item.insert("root".to_owned(), row.get("root").cloned().unwrap_or(Value::Null));
            Value::Object(item)
        })
        .collect();
        let mut options = Row::new();
        options.insert(
            "states".to_owned(),
            Value::Array(column("SELECT DISTINCT state FROM jobs ORDER BY state")?),
        );
        options.insert("projects".to_owned(), Value::Array(projects));
        options.insert(
            "agents".to_owned(),
            Value::Array(column(
                "SELECT DISTINCT agent FROM jobs WHERE agent != '' ORDER BY agent",
            )?),
        );
        options.insert(
            "targets".to_owned(),
            Value::Array(column(
                "SELECT DISTINCT target FROM attempts WHERE target != '' ORDER BY target",
            )?),
        );
        Ok(options)
    }

    pub fn detail(conn: &Connection, job_id: &str) -> Result<Option<Row>, StoreError> {
        let sql = format!(
            "SELECT j.*, {}, COALESCE(p.root, '') AS project_root, {TITLE_COLUMNS} \
             FROM jobs j LEFT JOIN projects p ON j.project_id = p.id{TITLE_JOINS} WHERE j.id = ?1",
            *DERIVED
        );
        Ok(query_row(conn, &sql, [job_id])?.map(with_title))
    }

    /// Two-tier retention: delete terminal jobs last updated before `rows_before`, and null the content of those before
    /// `content_before`. `remove` deletes a job's files and treats a missing file as removed. A job whose `remove`
    /// fails keeps its row and `content_pruned=0`, so the next sweep retries it.
    pub fn prune(
        conn: &Transaction,
        content_before: &str,
        rows_before: &str,
        remove: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> Result<Pruned, StoreError> {
        let ids = |sql: String, before: &str| -> Result<Vec<String>, StoreError> {
            let mut statement = conn.prepare(&sql)?;
            let values = terminal_values()
                .into_iter()
                .chain(std::iter::once(SqlValue::Text(before.to_owned())));
            let rows =
                statement.query_map(params_from_iter(values), |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        };
        let marks = terminal_sql();
        let mut pruned = Pruned::default();
        let expired = ids(
            format!("SELECT id FROM jobs WHERE state IN ({marks}) AND updated_at < ?"),
            rows_before,
        )?;
        pruned.rows = expired
            .into_iter()
            .filter(|id| removed(remove, id))
            .collect();
        for job_id in &pruned.rows {
            conn.execute("DELETE FROM jobs WHERE id=?1", [job_id])?;
        }
        let stale = ids(
            format!(
                "SELECT id FROM jobs WHERE state IN ({marks}) AND updated_at < ? AND content_pruned=0"
            ),
            content_before,
        )?;
        pruned.content = stale.into_iter().filter(|id| removed(remove, id)).collect();
        for job_id in &pruned.content {
            conn.execute(
                "UPDATE jobs SET prompt=NULL, result=NULL, content_pruned=1 WHERE id=?1",
                [job_id],
            )?;
        }
        for job_id in &pruned.content {
            conn.execute("UPDATE attempts SET steps=NULL WHERE job_id=?1", [job_id])?;
        }
        Ok(pruned)
    }
}

pub async fn upsert_project(
    db: &Database,
    project_id: &str,
    root: &str,
) -> Result<Row, StoreError> {
    let (project_id, root) = (project_id.to_owned(), root.to_owned());
    super::write(db, move |conn| {
        sync::upsert_project(conn, &project_id, &root)
    })
    .await
}

pub async fn get_project(db: &Database, project_id: &str) -> Result<Option<Row>, StoreError> {
    let project_id = project_id.to_owned();
    super::read(db, move |conn| sync::get_project(conn, &project_id)).await
}

pub async fn list_projects(db: &Database) -> Result<Vec<Row>, StoreError> {
    super::read(db, sync::list_projects).await
}

pub async fn create(db: &Database, job: NewJob) -> Result<(), StoreError> {
    super::write(db, move |conn| sync::create(conn, &job)).await
}

pub async fn create_host(db: &Database, job: NewHostJob) -> Result<(), StoreError> {
    super::write(db, move |conn| sync::create_host(conn, &job)).await
}

pub async fn record(db: &Database, job_id: &str) -> Result<Option<Row>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::record(conn, &job_id)).await
}

pub async fn start(db: &Database, job_id: &str) -> Result<bool, StoreError> {
    let job_id = job_id.to_owned();
    super::write(db, move |conn| sync::start(conn, &job_id)).await
}

pub async fn set_pgid(db: &Database, job_id: &str, pgid: i64) -> Result<(), StoreError> {
    let job_id = job_id.to_owned();
    super::write(db, move |conn| sync::set_pgid(conn, &job_id, pgid)).await
}

pub async fn set_dismissed(
    db: &Database,
    job_id: &str,
    dismissed: bool,
) -> Result<&'static str, StoreError> {
    let job_id = job_id.to_owned();
    super::write(db, move |conn| {
        sync::set_dismissed(conn, &job_id, dismissed)
    })
    .await
}

pub async fn finish(
    db: &Database,
    job_id: &str,
    state: &str,
    finish: FinishJob,
) -> Result<bool, StoreError> {
    let (job_id, state) = (job_id.to_owned(), state.to_owned());
    super::write(db, move |conn| sync::finish(conn, &job_id, &state, &finish)).await
}

pub async fn finish_host(
    db: &Database,
    job_id: &str,
    state: &str,
    result: &str,
    error: &str,
    model: &str,
) -> Result<bool, StoreError> {
    let (job_id, state, result, error, model) = (
        job_id.to_owned(),
        state.to_owned(),
        result.to_owned(),
        error.to_owned(),
        model.to_owned(),
    );
    super::write(db, move |conn| {
        sync::finish_host(conn, &job_id, &state, &result, &error, &model)
    })
    .await
}

pub async fn interrupt_running(db: &Database) -> Result<Vec<Row>, StoreError> {
    super::write(db, sync::interrupt_running).await
}

pub async fn queued(db: &Database) -> Result<Vec<(String, String)>, StoreError> {
    super::read(db, sync::queued).await
}

pub async fn active_counts(db: &Database) -> Result<ActiveCounts, StoreError> {
    super::read(db, sync::active_counts).await
}

pub async fn live(db: &Database, limit: i64) -> Result<Vec<Row>, StoreError> {
    super::read(db, move |conn| sync::live(conn, limit)).await
}

pub async fn active_overview(db: &Database) -> Result<Vec<Row>, StoreError> {
    super::read(db, sync::active_overview).await
}

pub async fn recent_failures(
    db: &Database,
    since: &str,
    limit: i64,
) -> Result<(i64, Vec<Row>), StoreError> {
    let since = since.to_owned();
    super::read(db, move |conn| sync::recent_failures(conn, &since, limit)).await
}

pub async fn for_project(db: &Database, project_id: &str) -> Result<Vec<Row>, StoreError> {
    let project_id = project_id.to_owned();
    super::read(db, move |conn| sync::for_project(conn, &project_id)).await
}

pub async fn overview(
    db: &Database,
    project_id: &str,
    recent_limit: i64,
) -> Result<(Vec<Row>, Vec<Row>, i64), StoreError> {
    let project_id = project_id.to_owned();
    super::read(db, move |conn| {
        sync::overview(conn, &project_id, recent_limit)
    })
    .await
}

pub async fn checkout_active(db: &Database, project_id: &str) -> Result<bool, StoreError> {
    let project_id = project_id.to_owned();
    super::read(db, move |conn| sync::checkout_active(conn, &project_id)).await
}

pub async fn summaries(
    db: &Database,
    filter: SummaryFilter,
) -> Result<(Vec<Row>, Option<String>), StoreError> {
    super::read(db, move |conn| sync::summaries(conn, &filter)).await
}

pub async fn filter_options(db: &Database) -> Result<Row, StoreError> {
    super::read(db, sync::filter_options).await
}

pub async fn detail(db: &Database, job_id: &str) -> Result<Option<Row>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::detail(conn, &job_id)).await
}

/// Retention. `remove` deletes the files of one job and fails with an I/O error when it cannot.
pub async fn prune(
    db: &Database,
    content_before: &str,
    rows_before: &str,
    mut remove: impl FnMut(&str) -> io::Result<()> + Send + 'static,
) -> Result<Pruned, StoreError> {
    let (content_before, rows_before) = (content_before.to_owned(), rows_before.to_owned());
    super::write(db, move |conn| {
        sync::prune(conn, &content_before, &rows_before, &mut remove)
    })
    .await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::boards::PostQuery;
    use super::super::testing::{add_job, count, db_with_project, job, reject_inserts, sql};
    use super::super::transcripts::Transcripts;
    use super::*;

    fn text(row: &Row, key: &str) -> String {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or("<null>")
            .to_owned()
    }

    async fn record(db: &Database, job_id: &str) -> Row {
        super::record(db, job_id).await.unwrap().unwrap()
    }

    fn done(result: &str, target: &str) -> FinishJob {
        FinishJob {
            result: result.to_owned(),
            target: target.to_owned(),
            ..FinishJob::default()
        }
    }

    #[tokio::test]
    async fn the_overview_queries_use_the_existing_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let plans = db
            .write(|tx| {
                let queries = [
                    (ACTIVE_OVERVIEW_SQL.as_str(), "jobs_state_idx"),
                    (RECENT_FAILURES_COUNT_SQL, "jobs_state_finished_idx"),
                    (RECENT_FAILURES_SQL.as_str(), "jobs_state_finished_idx"),
                ];
                let mut plans = Vec::new();
                for (query, index) in queries {
                    let mut explain = tx.prepare(&format!("EXPLAIN QUERY PLAN {query}"))?;
                    for parameter in 1..=explain.parameter_count() {
                        explain.raw_bind_parameter(parameter, 10)?;
                    }
                    let mut rows = explain.raw_query();
                    let mut steps = Vec::new();
                    while let Some(row) = rows.next()? {
                        steps.push(row.get::<_, String>("detail")?);
                    }
                    plans.push((index, steps));
                }
                Ok::<_, rusqlite::Error>(plans)
            })
            .await
            .unwrap();
        assert_eq!(plans.len(), 3);
        for (index, steps) in plans {
            assert!(steps.iter().any(|step| step.contains(index)), "{steps:?}");
        }
    }

    #[tokio::test]
    async fn create_start_and_finish_succeeds_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        assert_eq!(text(&record(&db, "j").await, "state"), "queued");
        assert!(start(&db, "j").await.unwrap());
        assert!(!start(&db, "j").await.unwrap());
        assert!(
            finish(&db, "j", "succeeded", done("done", "t1"))
                .await
                .unwrap()
        );
        let row = record(&db, "j").await;
        assert_eq!(
            (
                text(&row, "state"),
                text(&row, "result"),
                text(&row, "target")
            ),
            ("succeeded".to_owned(), "done".to_owned(), "t1".to_owned())
        );
        assert!(!text(&row, "finished_at").is_empty());
        assert_eq!(text(&row, "owner"), "daemon");
    }

    #[tokio::test]
    async fn a_terminal_write_on_a_terminal_job_changes_nothing_and_reports_the_loss() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        start(&db, "j").await.unwrap();
        let stop = FinishJob {
            error: "stop".to_owned(),
            ..FinishJob::default()
        };
        assert!(finish(&db, "j", "cancelled", stop).await.unwrap());
        let before = record(&db, "j").await;
        let late = FinishJob {
            result: "late".to_owned(),
            target: "t1".to_owned(),
            model: "m".to_owned(),
            duration_ms: Some(5),
            ..FinishJob::default()
        };
        assert!(!finish(&db, "j", "succeeded", late).await.unwrap());
        assert_eq!(record(&db, "j").await, before);
        assert!(attempts::for_job(&db, "j").await.unwrap().is_empty());
        assert!(
            !finish(&db, "missing", "failed", FinishJob::default())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn finish_writes_the_state_and_the_final_attempt_in_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        start(&db, "j").await.unwrap();
        reject_inserts(&db, "attempts").await;
        let error = finish(&db, "j", "succeeded", done("done", "t1"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("attempts rejected"), "{error}");
        let row = record(&db, "j").await;
        assert_eq!(
            (text(&row, "state"), row["result"].clone()),
            ("running".to_owned(), Value::Null)
        );
    }

    #[tokio::test]
    async fn finish_records_the_attempt_with_derived_job_fields() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        start(&db, "j").await.unwrap();
        let tokens = Tokens {
            input: Some(10),
            output: Some(4),
            context_used: Some(7),
            ..Tokens::default()
        };
        let args = FinishJob {
            result: "r".to_owned(),
            target: "t1".to_owned(),
            model: "m1".to_owned(),
            duration_ms: Some(120),
            tokens,
            ..FinishJob::default()
        };
        finish(&db, "j", "succeeded", args).await.unwrap();
        let rows = attempts::for_job(&db, "j").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0]["seq"].clone(),
                text(&rows[0], "reason"),
                text(&rows[0], "state"),
                text(&rows[0], "target")
            ),
            (
                json!(1),
                "initial".to_owned(),
                "succeeded".to_owned(),
                "t1".to_owned()
            )
        );
        let row = record(&db, "j").await;
        assert_eq!(
            [
                &row["model"],
                &row["duration_ms"],
                &row["tok_input"],
                &row["tok_output"],
                &row["tok_context_used"]
            ],
            [&json!("m1"), &json!(120), &json!(10), &json!(4), &json!(7)]
        );
        assert_eq!(row["tok_cache_read"], Value::Null);
    }

    #[tokio::test]
    async fn finish_with_an_attempt_count_adds_retry_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        start(&db, "j").await.unwrap();
        attempts::begin(&db, "j", "t1", "").await.unwrap();
        let args = FinishJob {
            target: "t1".to_owned(),
            attempts: Some(3),
            duration_ms: Some(9),
            tokens: Tokens {
                input: Some(1),
                ..Tokens::default()
            },
            ..FinishJob::default()
        };
        finish(&db, "j", "succeeded", args).await.unwrap();
        let rows = attempts::for_job(&db, "j").await.unwrap();
        let shape: Vec<(Value, String)> = rows
            .iter()
            .map(|row| (row["seq"].clone(), text(row, "reason")))
            .collect();
        assert_eq!(
            shape,
            [
                (json!(1), "initial".to_owned()),
                (json!(2), "retry".to_owned()),
                (json!(3), "retry".to_owned())
            ]
        );
        let states: Vec<String> = rows.iter().map(|row| text(row, "state")).collect();
        assert_eq!(states, ["failed", "failed", "succeeded"]);
        assert_eq!(record(&db, "j").await["duration_ms"], json!(9));
        let counts = attempts::counts_by_reason(&db, "0000").await.unwrap();
        assert_eq!(
            counts
                .iter()
                .map(|(key, value)| (key.as_str(), *value))
                .collect::<Vec<_>>(),
            [("initial", 1), ("retry", 2)]
        );
    }

    #[tokio::test]
    async fn finish_without_attempt_data_adds_no_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        let args = FinishJob {
            error: "before execution".to_owned(),
            ..FinishJob::default()
        };
        finish(&db, "j", "cancelled", args).await.unwrap();
        assert!(attempts::for_job(&db, "j").await.unwrap().is_empty());
        assert_eq!(text(&record(&db, "j").await, "target"), "");
    }

    #[tokio::test]
    async fn interrupt_running_marks_only_running_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for name in ["queued", "running", "done"] {
            add_job(&db, name).await;
        }
        start(&db, "running").await.unwrap();
        start(&db, "done").await.unwrap();
        finish(&db, "done", "succeeded", FinishJob::default())
            .await
            .unwrap();
        attempts::begin(&db, "running", "t1", "").await.unwrap();
        let rows = interrupt_running(&db).await.unwrap();
        assert_eq!(
            rows.iter().map(|row| text(row, "id")).collect::<Vec<_>>(),
            ["running"]
        );
        assert_eq!(text(&record(&db, "running").await, "state"), "interrupted");
        assert_eq!(text(&record(&db, "queued").await, "state"), "queued");
        assert_eq!(text(&record(&db, "done").await, "state"), "succeeded");
        assert_eq!(
            text(
                &attempts::for_job(&db, "running").await.unwrap()[0],
                "state"
            ),
            "interrupted"
        );
    }

    async fn expire(db: &Database, names: &[&str]) {
        for name in names {
            add_job(db, name).await;
            finish(db, name, "succeeded", done("text", "t"))
                .await
                .unwrap();
        }
        sql(db, "UPDATE jobs SET updated_at='2026-01-01'").await;
    }

    #[tokio::test]
    async fn two_tier_retention_prunes_content_then_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let store = Transcripts::for_database(&db);
        for name in ["recent", "stale", "ancient"] {
            add_job(&db, name).await;
            finish(&db, name, "succeeded", done("text", "t"))
                .await
                .unwrap();
            store
                .append(&db, name, vec![json!({"kind": "x"})])
                .await
                .unwrap();
            store.write_result(name, "text").unwrap();
        }
        sql(
            &db,
            "UPDATE jobs SET updated_at='2000-01-01' WHERE id='ancient'",
        )
        .await;
        sql(
            &db,
            "UPDATE jobs SET updated_at='2026-01-01' WHERE id='stale'",
        )
        .await;
        let remover = store.clone();
        let pruned = prune(&db, "2026-06-01", "2025-01-01", move |id| {
            remover.remove(id)
        })
        .await
        .unwrap();
        assert_eq!(pruned.content, ["stale"]);
        assert_eq!(pruned.rows, ["ancient"]);
        let stale = record(&db, "stale").await;
        assert_eq!(
            (&stale["prompt"], &stale["result"], &stale["content_pruned"]),
            (&Value::Null, &Value::Null, &json!(1))
        );
        assert!(super::record(&db, "ancient").await.unwrap().is_none());
        assert!(attempts::for_job(&db, "ancient").await.unwrap().is_empty());
        assert_eq!(text(&record(&db, "recent").await, "prompt"), "hello");
        assert!(!store.stream_path("stale").exists() && !store.result_path("stale").exists());
        assert!(store.stream_path("recent").exists());
    }

    #[tokio::test]
    async fn a_failed_file_removal_keeps_the_content_and_the_next_sweep_retries() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let store = Transcripts::for_database(&db);
        expire(&db, &["stale"]).await;
        store.write_result("stale", "text").unwrap();
        let failing = Arc::new(AtomicBool::new(true));
        let remover = |store: Transcripts, failing: Arc<AtomicBool>| {
            move |id: &str| {
                if failing.load(Ordering::SeqCst) {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
                } else {
                    store.remove(id)
                }
            }
        };
        let pruned = prune(
            &db,
            "2026-06-01",
            "2025-01-01",
            remover(store.clone(), failing.clone()),
        )
        .await
        .unwrap();
        assert!(pruned.content.is_empty());
        let row = record(&db, "stale").await;
        assert_eq!(
            (
                &row["content_pruned"],
                text(&row, "prompt"),
                text(&row, "result")
            ),
            (&json!(0), "hello".to_owned(), "text".to_owned())
        );
        assert!(store.result_path("stale").exists());
        failing.store(false, Ordering::SeqCst);
        let pruned = prune(
            &db,
            "2026-06-01",
            "2025-01-01",
            remover(store.clone(), failing),
        )
        .await
        .unwrap();
        assert_eq!(pruned.content, ["stale"]);
        assert_eq!(record(&db, "stale").await["content_pruned"], json!(1));
        assert!(!store.result_path("stale").exists());
    }

    #[tokio::test]
    async fn row_retention_keeps_the_row_when_its_files_cannot_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        expire(&db, &["ancient"]).await;
        let pruned = prune(&db, "2026-06-01", "2027-01-01", |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
        })
        .await
        .unwrap();
        assert!(pruned.rows.is_empty());
        assert!(super::record(&db, "ancient").await.unwrap().is_some());
        let pruned = prune(&db, "2026-06-01", "2027-01-01", |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(pruned.rows, ["ancient"]);
        assert!(super::record(&db, "ancient").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn set_dismissed_allows_dismissable_states_without_touching_updated_at() {
        for state in ["failed", "cancelled", "interrupted"] {
            let dir = tempfile::tempdir().unwrap();
            let db = db_with_project(&dir).await;
            add_job(&db, "j").await;
            if state == "interrupted" {
                start(&db, "j").await.unwrap();
                interrupt_running(&db).await.unwrap();
            } else {
                let args = FinishJob {
                    error: "err".to_owned(),
                    ..FinishJob::default()
                };
                finish(&db, "j", state, args).await.unwrap();
            }
            sql(
                &db,
                "UPDATE jobs SET updated_at = '2026-01-01T00:00:00+00:00' WHERE id = 'j'",
            )
            .await;
            assert_eq!(set_dismissed(&db, "j", true).await.unwrap(), "updated");
            let row = record(&db, "j").await;
            assert_eq!(
                (&row["dismissed"], text(&row, "updated_at")),
                (&json!(1), "2026-01-01T00:00:00+00:00".to_owned()),
                "{state}"
            );
            assert_eq!(set_dismissed(&db, "j", true).await.unwrap(), "updated");
            assert_eq!(record(&db, "j").await["dismissed"], json!(1));
            assert_eq!(set_dismissed(&db, "j", false).await.unwrap(), "updated");
            let row = record(&db, "j").await;
            assert_eq!(
                (&row["dismissed"], text(&row, "updated_at")),
                (&json!(0), "2026-01-01T00:00:00+00:00".to_owned())
            );
        }
    }

    #[tokio::test]
    async fn set_dismissed_refuses_other_states_and_unknown_jobs() {
        for state in ["queued", "running", "succeeded"] {
            let dir = tempfile::tempdir().unwrap();
            let db = db_with_project(&dir).await;
            add_job(&db, "j").await;
            if state == "running" {
                start(&db, "j").await.unwrap();
            } else if state == "succeeded" {
                finish(&db, "j", "succeeded", done("ok", "")).await.unwrap();
            }
            sql(
                &db,
                "UPDATE jobs SET updated_at = '2026-01-01T00:00:00+00:00' WHERE id = 'j'",
            )
            .await;
            assert_eq!(
                set_dismissed(&db, "j", true).await.unwrap(),
                "invalid_state"
            );
            let row = record(&db, "j").await;
            assert_eq!(
                (&row["dismissed"], text(&row, "updated_at")),
                (&json!(0), "2026-01-01T00:00:00+00:00".to_owned())
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        assert_eq!(
            set_dismissed(&db, "missing", true).await.unwrap(),
            "unknown_job"
        );
    }

    // The result posts of board jobs.

    const LIMIT: usize = boards::MAX_POST_BYTES;

    async fn board_job(
        db: &Database,
        job_id: &str,
        host: bool,
    ) -> super::super::board_views::BoardView {
        let board = match db.board("p", "wave").await.unwrap() {
            Some(board) => board,
            None => db
                .create_board(
                    "p",
                    "wave",
                    vec![json!({"number": 1, "title": "One", "files": ["one"], "depends_on": []})],
                )
                .await
                .unwrap(),
        };
        if host {
            create_host(
                db,
                NewHostJob {
                    job_id: job_id.to_owned(),
                    project_id: "p".to_owned(),
                    agent: "worker".to_owned(),
                    profile: "host".to_owned(),
                    prompt: "hello".to_owned(),
                    plan_json: "{}".to_owned(),
                    session: "wave".to_owned(),
                    board_id: board.id.clone(),
                    phase: 1,
                    role: String::new(),
                },
            )
            .await
            .unwrap();
        } else {
            let mut new = job(job_id);
            new.board_id = Some(board.id.clone());
            new.phase = Some(1);
            create(db, new).await.unwrap();
            start(db, job_id).await.unwrap();
        }
        board
    }

    async fn results(db: &Database, board_id: &str) -> Vec<super::super::board_views::PostView> {
        db.posts(
            board_id,
            PostQuery {
                kind: Some("result".to_owned()),
                ..PostQuery::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_succeeded_board_job_gets_one_result_post_with_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", false).await;
        assert!(
            finish(&db, "j", "succeeded", done("the reply", "t1"))
                .await
                .unwrap()
        );
        let posts = results(&db, &board.id).await;
        assert_eq!(posts.len(), 1);
        let post = &posts[0];
        assert_eq!(
            (
                post.author_kind.as_str(),
                post.author_job_id.as_deref(),
                post.phase,
                post.body.as_str(),
                post.mentions.len()
            ),
            ("job", Some("j"), Some(1), "the reply", 0)
        );
        assert!(
            !finish(&db, "j", "succeeded", done("again", "t1"))
                .await
                .unwrap()
        );
        let bodies: Vec<String> = results(&db, &board.id)
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, ["the reply"]);
    }

    #[tokio::test]
    async fn a_succeeded_job_stores_its_sticky_route() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        start(&db, "j").await.unwrap();
        finish(&db, "j", "succeeded", done("ok", "t1"))
            .await
            .unwrap();
        assert_eq!(
            sessions::sticky_target(&db, "p", "s", "advise")
                .await
                .unwrap(),
            "t1"
        );
        add_job(&db, "k").await;
        finish(&db, "k", "failed", done("", "t2")).await.unwrap();
        assert_eq!(
            sessions::sticky_target(&db, "p", "s", "advise")
                .await
                .unwrap(),
            "t1"
        );
    }

    #[tokio::test]
    async fn a_host_job_closed_succeeded_gets_one_result_post() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", true).await;
        assert!(
            finish_host(&db, "j", "succeeded", "ERP reply", "", "")
                .await
                .unwrap()
        );
        let posts = results(&db, &board.id).await;
        assert_eq!(posts.len(), 1);
        assert_eq!(
            (
                posts[0].author_kind.as_str(),
                posts[0].author_job_id.as_deref(),
                posts[0].phase,
                posts[0].body.as_str()
            ),
            ("job", Some("j"), Some(1), "ERP reply")
        );
        assert!(
            !finish_host(&db, "j", "succeeded", "late", "", "")
                .await
                .unwrap()
        );
        assert_eq!(results(&db, &board.id).await.len(), 1);
    }

    #[tokio::test]
    async fn a_job_that_does_not_succeed_gets_no_result_post() {
        for state in ["failed", "cancelled"] {
            let dir = tempfile::tempdir().unwrap();
            let db = db_with_project(&dir).await;
            let board = board_job(&db, "daemon-job", false).await;
            board_job(&db, "host-job", true).await;
            let args = FinishJob {
                result: "partial".to_owned(),
                error: "stop".to_owned(),
                ..FinishJob::default()
            };
            assert!(finish(&db, "daemon-job", state, args).await.unwrap());
            assert!(
                finish_host(&db, "host-job", state, "partial", "stop", "")
                    .await
                    .unwrap()
            );
            assert!(results(&db, &board.id).await.is_empty(), "{state}");
        }
    }

    #[tokio::test]
    async fn interrupted_jobs_and_jobs_without_a_board_get_no_result_post() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", false).await;
        interrupt_running(&db).await.unwrap();
        assert!(results(&db, &board.id).await.is_empty());
        add_job(&db, "plain").await;
        start(&db, "plain").await.unwrap();
        assert!(
            finish(&db, "plain", "succeeded", done("done", ""))
                .await
                .unwrap()
        );
        assert_eq!(count(&db, "SELECT COUNT(*) FROM posts").await, 0);
    }

    #[tokio::test]
    async fn the_result_post_and_the_finish_commit_together() {
        for host in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = db_with_project(&dir).await;
            board_job(&db, "j", host).await;
            reject_inserts(&db, "posts").await;
            let error = if host {
                finish_host(&db, "j", "succeeded", "done", "", "")
                    .await
                    .unwrap_err()
            } else {
                finish(&db, "j", "succeeded", done("done", "t1"))
                    .await
                    .unwrap_err()
            };
            assert!(error.to_string().contains("posts rejected"), "{error}");
            let row = record(&db, "j").await;
            assert_eq!(
                (text(&row, "state"), row["result"].clone()),
                ("running".to_owned(), Value::Null),
                "host={host}"
            );
        }
    }

    #[tokio::test]
    async fn a_reply_above_the_post_limit_is_cut_with_a_full_result_line() {
        for host in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = db_with_project(&dir).await;
            let board = board_job(&db, "j", host).await;
            let reply = "\u{e9}".repeat(LIMIT / 2 + 10);
            if host {
                finish_host(&db, "j", "succeeded", &reply, "", "")
                    .await
                    .unwrap();
            } else {
                finish(&db, "j", "succeeded", done(&reply, ""))
                    .await
                    .unwrap();
            }
            let posts = results(&db, &board.id).await;
            assert_eq!(posts.len(), 1);
            let body = &posts[0].body;
            assert!(
                body.len() <= LIMIT && body.len() >= LIMIT - 1,
                "{}",
                body.len()
            );
            let (head, last) = body.rsplit_once('\n').unwrap();
            assert_eq!(last, "Full result: job j");
            assert!(!head.is_empty() && head.chars().all(|character| character == '\u{e9}'));
            assert_eq!(text(&record(&db, "j").await, "result"), reply);
        }
    }

    #[tokio::test]
    async fn a_reply_at_the_post_limit_is_kept_whole_and_secrets_are_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", false).await;
        let reply = "x".repeat(LIMIT);
        finish(&db, "j", "succeeded", done(&reply, ""))
            .await
            .unwrap();
        let bodies: Vec<String> = results(&db, &board.id)
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, [reply]);

        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", false).await;
        finish(&db, "j", "succeeded", done("api_key=abc123 done", ""))
            .await
            .unwrap();
        let bodies: Vec<String> = results(&db, &board.id)
            .await
            .into_iter()
            .map(|post| post.body)
            .collect();
        assert_eq!(bodies, ["api_key=[REDACTED] done"]);
    }

    #[tokio::test]
    async fn an_empty_reply_still_gets_one_result_post() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "j", false).await;
        finish(&db, "j", "succeeded", done("  ", "")).await.unwrap();
        let posts = results(&db, &board.id).await;
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].body, EMPTY_REPLY);
    }

    // Projects, listings, and cursors: the Python store tests cover these through the dashboard API tests.

    #[tokio::test]
    async fn a_project_keeps_its_first_id_and_creation_time_for_one_root() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let first = get_project(&db, "p").await.unwrap().unwrap();
        let again = upsert_project(&db, "other-id", "/p").await.unwrap();
        assert_eq!(
            (&again["id"], &again["created_at"]),
            (&first["id"], &first["created_at"])
        );
        upsert_project(&db, "q", "/a").await.unwrap();
        let roots: Vec<String> = list_projects(&db)
            .await
            .unwrap()
            .iter()
            .map(|row| text(row, "root"))
            .collect();
        assert_eq!(roots, ["/a", "/p"]);
        assert!(get_project(&db, "missing").await.unwrap().is_none());
    }

    #[test]
    fn cursors_round_trip_and_match_the_python_encoding() {
        let cursor = encode_cursor("2026-12-22T19:30:49.787341+00:00", "job-\u{e9}");
        assert_eq!(
            cursor,
            "WyIyMDI2LTEyLTIyVDE5OjMwOjQ5Ljc4NzM0MSswMDowMCIsICJqb2ItXHUwMGU5Il0="
        );
        assert_eq!(
            decode_cursor(&cursor).unwrap(),
            (
                "2026-12-22T19:30:49.787341+00:00".to_owned(),
                "job-\u{e9}".to_owned()
            )
        );
        for bad in [
            "",
            "!!!",
            "WyJhIl0=",
            "bm90LWpzb24=",
            "WyJhIiwgMV0=",
            "\u{e9}",
        ] {
            assert_eq!(
                decode_cursor(bad).unwrap_err().to_string(),
                "Invalid cursor",
                "{bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn summaries_page_with_a_cursor_and_filter() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for (index, name) in ["a", "b", "c"].into_iter().enumerate() {
            add_job(&db, name).await;
            let query = format!(
                "UPDATE jobs SET created_at='2026-12-2{index}T00:00:00+00:00' WHERE id='{name}'"
            );
            db.write(move |tx| tx.execute_batch(&query)).await.unwrap();
        }
        finish(
            &db,
            "b",
            "failed",
            FinishJob {
                target: "t9".to_owned(),
                ..FinishJob::default()
            },
        )
        .await
        .unwrap();
        let (page, next) = summaries(
            &db,
            SummaryFilter {
                limit: 2,
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            page.iter().map(|row| text(row, "id")).collect::<Vec<_>>(),
            ["c", "b"]
        );
        let next = next.unwrap();
        assert_eq!(
            decode_cursor(&next).unwrap(),
            ("2026-12-21T00:00:00+00:00".to_owned(), "b".to_owned())
        );
        let (rest, none) = summaries(
            &db,
            SummaryFilter {
                limit: 2,
                cursor: Some(next),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            rest.iter().map(|row| text(row, "id")).collect::<Vec<_>>(),
            ["a"]
        );
        assert!(none.is_none());
        let first = &page[0];
        assert_eq!(first.keys().next_back().unwrap(), "host");
        assert_eq!(
            (&first["dismissed"], &first["host"], &first["title"]),
            (&json!(false), &json!(false), &json!("hello"))
        );
        let (by_target, _) = summaries(
            &db,
            SummaryFilter {
                target: Some("t9".to_owned()),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            by_target
                .iter()
                .map(|row| text(row, "id"))
                .collect::<Vec<_>>(),
            ["b"]
        );
        let (found, _) = summaries(
            &db,
            SummaryFilter {
                q: Some("T9".to_owned()),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(found.len(), 1);
        let (none_found, _) = summaries(
            &db,
            SummaryFilter {
                q: Some("100%".to_owned()),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert!(none_found.is_empty());
        set_dismissed(&db, "b", true).await.unwrap();
        let (visible, _) = summaries(&db, SummaryFilter::default()).await.unwrap();
        assert_eq!(visible.len(), 2);
        let (all, _) = summaries(
            &db,
            SummaryFilter {
                show_dismissed: true,
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(all.len(), 3);
        let (excluded, _) = summaries(
            &db,
            SummaryFilter {
                excluded_project_ids: Some(vec!["p".to_owned()]),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert!(excluded.is_empty());
        let (empty_ids, cursor) = summaries(
            &db,
            SummaryFilter {
                project_ids: Some(Vec::new()),
                ..SummaryFilter::default()
            },
        )
        .await
        .unwrap();
        assert!(empty_ids.is_empty() && cursor.is_none());
    }

    #[tokio::test]
    async fn summaries_filter_by_state_project_and_agent_and_search_literally() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for name in ["job_test_0", "job_test_1", "job_test_2"] {
            add_job(&db, name).await;
        }
        sql(
            &db,
            "INSERT INTO projects(id, root, created_at) VALUES ('p2', '/p2', 'now');
             UPDATE jobs SET state='running' WHERE id='job_test_0';
             UPDATE jobs SET project_id='p2' WHERE id='job_test_2';
             UPDATE jobs SET agent='worker' WHERE id='job_test_1'",
        )
        .await;
        let some = |value: &str| Some(value.to_owned());
        for (filter, expected) in [
            (
                SummaryFilter {
                    state: some("running"),
                    ..SummaryFilter::default()
                },
                vec!["job_test_0"],
            ),
            (
                SummaryFilter {
                    project_id: some("p2"),
                    ..SummaryFilter::default()
                },
                vec!["job_test_2"],
            ),
            (
                SummaryFilter {
                    agent: some("advise"),
                    ..SummaryFilter::default()
                },
                vec!["job_test_0", "job_test_2"],
            ),
            (
                SummaryFilter {
                    q: some("_test_"),
                    ..SummaryFilter::default()
                },
                vec!["job_test_0", "job_test_1", "job_test_2"],
            ),
            // As a wildcard, the underscore would match "job".
            (
                SummaryFilter {
                    q: some("jo_"),
                    ..SummaryFilter::default()
                },
                Vec::new(),
            ),
        ] {
            let (page, _) = summaries(&db, filter).await.unwrap();
            let mut ids: Vec<String> = page.iter().map(|row| text(row, "id")).collect();
            ids.sort();
            assert_eq!(ids, expected);
        }
    }

    #[tokio::test]
    async fn summaries_reject_bad_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for (filter, message) in [
            (
                SummaryFilter {
                    limit: 0,
                    ..SummaryFilter::default()
                },
                "limit must be between 1 and 200",
            ),
            (
                SummaryFilter {
                    limit: 201,
                    ..SummaryFilter::default()
                },
                "limit must be between 1 and 200",
            ),
            (
                SummaryFilter {
                    project_id: Some("p".to_owned()),
                    project_ids: Some(vec!["p".to_owned()]),
                    ..SummaryFilter::default()
                },
                "Cannot filter by both project and repo",
            ),
            (
                SummaryFilter {
                    q: Some("x".repeat(201)),
                    ..SummaryFilter::default()
                },
                "q must be at most 200 characters",
            ),
            (
                SummaryFilter {
                    cursor: Some("nope!".to_owned()),
                    ..SummaryFilter::default()
                },
                "Invalid cursor",
            ),
        ] {
            let error = summaries(&db, filter).await.unwrap_err();
            assert!(matches!(error, StoreError::Invalid(_)));
            assert_eq!(error.to_string(), message);
        }
    }

    #[tokio::test]
    async fn listings_report_active_live_overview_failures_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for name in ["q1", "r1", "f1", "s1"] {
            add_job(&db, name).await;
        }
        start(&db, "r1").await.unwrap();
        attempts::begin(&db, "r1", "t1", "high").await.unwrap();
        start(&db, "f1").await.unwrap();
        finish(
            &db,
            "f1",
            "failed",
            FinishJob {
                error: "\n  boom api_key=abc123\nlater".to_owned(),
                failure_kind: Some("transient".to_owned()),
                target: "t2".to_owned(),
                ..FinishJob::default()
            },
        )
        .await
        .unwrap();
        finish(&db, "s1", "succeeded", done("ok", "t3"))
            .await
            .unwrap();
        assert_eq!(
            active_counts(&db).await.unwrap(),
            ActiveCounts {
                queued: 1,
                running: 1
            }
        );
        assert_eq!(
            queued(&db).await.unwrap(),
            [("q1".to_owned(), "p".to_owned())]
        );
        let live_rows = live(&db, 50).await.unwrap();
        assert_eq!(live_rows.len(), 1);
        assert_eq!(
            (
                text(&live_rows[0], "id"),
                text(&live_rows[0], "target"),
                text(&live_rows[0], "project_root")
            ),
            ("r1".to_owned(), "t1".to_owned(), "/p".to_owned())
        );
        assert!(live(&db, 0).await.unwrap().is_empty());
        let overview_rows = active_overview(&db).await.unwrap();
        assert_eq!(
            overview_rows
                .iter()
                .map(|row| text(row, "id"))
                .collect::<Vec<_>>(),
            ["q1", "r1"]
        );
        assert_eq!(
            (
                text(&overview_rows[1], "effective_reasoning"),
                overview_rows[1]["attempt_seq"].clone(),
                overview_rows[1]["title"].clone()
            ),
            ("high".to_owned(), json!(1), json!("hello"))
        );
        assert!(
            overview_rows[1].contains_key("plan_json")
                && !overview_rows[1].contains_key("prompt_head")
        );
        let (total, failures) = recent_failures(&db, "2000-01-01", 10).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(
            (
                text(&failures[0], "id"),
                text(&failures[0], "error_head"),
                text(&failures[0], "target")
            ),
            (
                "f1".to_owned(),
                "boom api_key=[REDACTED]".to_owned(),
                "t2".to_owned()
            )
        );
        assert!(!failures[0].contains_key("error"));
        assert_eq!(recent_failures(&db, "9999", 10).await.unwrap().0, 0);
        let (active, recent, older) = overview(&db, "p", 1).await.unwrap();
        assert_eq!((active.len(), recent.len(), older), (2, 1, 1));
        assert_eq!(for_project(&db, "p").await.unwrap().len(), 4);
        assert!(checkout_active(&db, "p").await.unwrap());
        set_pgid(&db, "r1", 42).await.unwrap();
        assert_eq!(record(&db, "r1").await["pgid"], json!(42));
        let options = filter_options(&db).await.unwrap();
        assert_eq!(
            Value::Object(options),
            json!({
                "states": ["failed", "queued", "running", "succeeded"],
                "projects": [{"id": "p", "root": "/p"}],
                "agents": ["advise"],
                "targets": ["t1", "t2", "t3"],
            })
        );
        let detail_row = detail(&db, "r1").await.unwrap().unwrap();
        assert_eq!(
            (
                text(&detail_row, "project_root"),
                text(&detail_row, "title"),
                text(&detail_row, "model")
            ),
            ("/p".to_owned(), "hello".to_owned(), "<null>".to_owned())
        );
        assert!(!detail_row.contains_key("board_slug"));
        assert!(detail(&db, "missing").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_host_job_starts_running_with_no_process() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = board_job(&db, "h", true).await;
        let row = record(&db, "h").await;
        assert_eq!(
            (
                text(&row, "state"),
                text(&row, "owner"),
                row["pgid"].clone(),
                text(&row, "board_id")
            ),
            (
                "running".to_owned(),
                "host".to_owned(),
                Value::Null,
                board.id
            )
        );
        assert!(!text(&row, "started_at").is_empty());
        let (page, _) = summaries(&db, SummaryFilter::default()).await.unwrap();
        assert_eq!(page[0]["host"], json!(true));
        assert!(!page[0].contains_key("owner"));
        assert_eq!(page[0]["title"], json!("wave \u{b7} Phase 1: One"));
    }
}
