//! Port of `server/src/refract/store/attempts.py`: attempt rows, one per target try of a job.

use indexmap::IndexMap;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, params, params_from_iter};
use serde_json::{Map, Value};

use super::questions;
use super::{Database, Row, StoreError, int_of, query_row, query_rows, sql_int, sql_text, text_of};
use crate::config::utc_now;

pub const HOST_TARGET: &str = "host";
/// The token keys of an attempt and the columns that hold them, in column order.
pub const TOKEN_COLUMNS: [(&str, &str); 6] = [
    ("context_used", "tok_context_used"),
    ("context_window", "tok_context_window"),
    ("input", "tok_input"),
    ("output", "tok_output"),
    ("cache_read", "tok_cache_read"),
    ("cache_write", "tok_cache_write"),
];
const SERIALIZED_KEYS: [&str; 11] = [
    "seq",
    "reason",
    "target",
    "backend",
    "model",
    "reasoning",
    "state",
    "failure_kind",
    "started_at",
    "finished_at",
    "duration_ms",
];

/// Token counters of one attempt. A counter that is None stays NULL.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub context_used: Option<i64>,
    pub context_window: Option<i64>,
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
}

impl Tokens {
    /// The counters in the column order of `TOKEN_COLUMNS`.
    pub fn values(&self) -> [Option<i64>; 6] {
        [
            self.context_used,
            self.context_window,
            self.input,
            self.output,
            self.cache_read,
            self.cache_write,
        ]
    }
}

/// The outcome of one attempt that `finish` records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptOutcome {
    pub failure_kind: Option<String>,
    pub replay_safe: bool,
    pub model: String,
    pub duration_ms: Option<i64>,
    pub tokens: Tokens,
}

/// The totals that `finish_job_attempts` writes on the last attempt of a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobAttemptsEnd {
    pub target: String,
    pub failure_kind: Option<String>,
    pub model: String,
    pub duration_ms: Option<i64>,
    pub tokens: Tokens,
    pub attempts: Option<i64>,
    pub replay_safe: Option<bool>,
}

/// Serialize one attempt row for MCP `wait` and dashboard job detail.
pub fn serialize(row: &Row) -> Row {
    let mut out = Row::new();
    for key in SERIALIZED_KEYS {
        out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert(
        "replay_safe".to_owned(),
        Value::Bool(int_of(row, "replay_safe").unwrap_or(0) != 0),
    );
    let mut tokens = Map::new();
    for (key, column) in TOKEN_COLUMNS {
        tokens.insert(
            key.to_owned(),
            row.get(column).cloned().unwrap_or(Value::Null),
        );
    }
    out.insert("tokens".to_owned(), Value::Object(tokens));
    out
}

/// The worker CLI session of the newest attempt that recorded one, or None.
pub fn latest_session(attempt_list: &[Row]) -> Option<String> {
    attempt_list.iter().rev().find_map(|item| {
        item.get("backend_session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

/// The backend that the stored plan names for `target`, or an empty string.
pub fn backend_for_target(plan_json: &str, target: &str) -> String {
    let Ok(Value::Object(plan)) = serde_json::from_str::<Value>(plan_json) else {
        return String::new();
    };
    let empty = Vec::new();
    let targets = match plan.get("targets") {
        None => &empty,
        Some(Value::Array(targets)) => targets,
        Some(_) => return String::new(),
    };
    targets
        .iter()
        .find(|item| {
            item.as_object()
                .is_some_and(|item| item.get("id").and_then(Value::as_str) == Some(target))
        })
        .and_then(|item| item.get("backend"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Decode a stored steps JSON column, or None when absent or malformed.
pub fn parse_steps(raw: Option<&str>) -> Option<Value> {
    match serde_json::from_str::<Value>(raw?) {
        Ok(parsed @ Value::Array(_)) => Some(parsed),
        _ => None,
    }
}

fn token_params(tokens: &Tokens) -> [SqlValue; 6] {
    tokens.values().map(sql_int)
}

/// The connection-level functions. They join the transaction of the caller.
pub mod sync {
    use super::*;

    pub fn for_job(conn: &Connection, job_id: &str) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(
            conn,
            "SELECT * FROM attempts WHERE job_id=?1 ORDER BY seq",
            [job_id],
        )?)
    }

    /// Attempts of daemon jobs started at or after `since`, counted by reason.
    pub fn counts_by_reason(
        conn: &Connection,
        since: &str,
    ) -> Result<IndexMap<String, i64>, StoreError> {
        let mut statement = conn.prepare(
            "SELECT a.reason, COUNT(*) FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id \
             WHERE a.started_at >= ?1 AND COALESCE(j.owner, 'daemon') != 'host' GROUP BY a.reason ORDER BY a.reason",
        )?;
        let rows = statement.query_map([since], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut counts = IndexMap::new();
        for row in rows {
            let (reason, count) = row?;
            counts.insert(reason, count);
        }
        Ok(counts)
    }

    /// Daemon job attempts started in `[since, until)` whose `new_session` is 1 or NULL, with job agent and project root.
    pub fn new_session_rows(
        conn: &Connection,
        since: &str,
        until: &str,
    ) -> Result<Vec<Row>, StoreError> {
        Ok(query_rows(
            conn,
            "SELECT a.target, a.backend, a.new_session, j.agent, COALESCE(p.root, '') AS project_root \
             FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id LEFT JOIN projects p ON p.id = j.project_id \
             WHERE a.started_at >= ?1 AND a.started_at < ?2 AND (a.new_session IS NULL OR a.new_session = 1) \
             AND COALESCE(j.owner, 'daemon') != 'host'",
            [since, until],
        )?)
    }

    /// Open an attempt on `target`; an open attempt on the same target is reused. Returns the attempt id.
    pub fn begin(
        conn: &Transaction,
        job_id: &str,
        target: &str,
        reasoning: &str,
    ) -> Result<i64, StoreError> {
        let rows = for_job(conn, job_id)?;
        let last = rows.last();
        if let Some(last) = last
            && text_of(last, "state") == "running"
        {
            if text_of(last, "target") == target {
                return Ok(int_of(last, "id").unwrap_or(0));
            }
            close(
                conn,
                int_of(last, "id").unwrap_or(0),
                "failed",
                Some("transient"),
            )?;
        }
        let reason = match last {
            None => "initial",
            Some(last) if text_of(last, "target") != target => "fallback",
            Some(_) => "retry",
        };
        insert(
            conn,
            job_id,
            rows.len() as i64 + 1,
            reason,
            target,
            "running",
            None,
            reasoning,
            None,
            "",
        )
    }

    /// Open a `running` attempt on `target` with the reason the runner chose. Returns the attempt id.
    pub fn begin_with_reason(
        conn: &Transaction,
        job_id: &str,
        target: &str,
        reason: &str,
        reasoning: &str,
        new_session: Option<bool>,
        backend_session_id: &str,
    ) -> Result<i64, StoreError> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM attempts WHERE job_id=?1",
            [job_id],
            |row| row.get(0),
        )?;
        insert(
            conn,
            job_id,
            count + 1,
            reason,
            target,
            "running",
            None,
            reasoning,
            new_session,
            backend_session_id,
        )
    }

    /// Store the worker CLI session that the attempt used; an empty ID changes nothing.
    pub fn record_session(
        conn: &Transaction,
        attempt_id: i64,
        backend_session_id: &str,
    ) -> Result<(), StoreError> {
        if !backend_session_id.is_empty() {
            conn.execute(
                "UPDATE attempts SET backend_session_id=?1 WHERE id=?2",
                params![backend_session_id, attempt_id],
            )?;
        }
        Ok(())
    }

    /// Open attempt 1 of a host job: target `host`, reason `initial`, and the model alias. Returns the attempt id.
    pub fn begin_host(conn: &Transaction, job_id: &str, model: &str) -> Result<i64, StoreError> {
        insert(
            conn,
            job_id,
            1,
            "initial",
            HOST_TARGET,
            "running",
            Some(model),
            "",
            None,
            "",
        )
    }

    /// Close one attempt with its own outcome, duration, and tokens. Its open questions expire in the same transaction.
    pub fn finish(
        conn: &Transaction,
        attempt_id: i64,
        state: &str,
        outcome: &AttemptOutcome,
    ) -> Result<(), StoreError> {
        update_final(conn, attempt_id, state, None, outcome)?;
        questions::sync::expire_open_for_attempt(conn, attempt_id)?;
        Ok(())
    }

    /// Close the job's attempt rows; the last one carries the final state and the job totals.
    ///
    /// With nothing to record (no attempt rows and no target) no row is written. An `attempts` count above the rows
    /// present adds `retry` rows so the table holds that many. `replay_safe` is the final attempt's value; rows closed
    /// before it were followed by a retry or fallback, which the runtime allows only for replay-safe attempts. A
    /// `resume` row can also follow an attempt that is not replay safe.
    pub fn finish_job_attempts(
        conn: &Transaction,
        job_id: &str,
        state: &str,
        end: &JobAttemptsEnd,
    ) -> Result<(), StoreError> {
        let rows = for_job(conn, job_id)?;
        let target = if end.target.is_empty() {
            rows.last()
                .map_or("", |row| text_of(row, "target"))
                .to_owned()
        } else {
            end.target.clone()
        };
        if rows.is_empty() && target.is_empty() {
            return Ok(());
        }
        let open_row = rows.last().filter(|row| text_of(row, "state") == "running");
        let wanted = end.attempts.filter(|count| *count != 0).unwrap_or(1);
        let total = wanted.max(rows.len() as i64 + i64::from(open_row.is_none()));
        let reusable = open_row.filter(|_| total == rows.len() as i64);
        let final_id = if let Some(open_row) = reusable {
            int_of(open_row, "id").unwrap_or(0)
        } else {
            if let Some(open_row) = open_row {
                close(
                    conn,
                    int_of(open_row, "id").unwrap_or(0),
                    "failed",
                    Some("transient"),
                )?;
            }
            let mut final_id = 0;
            for seq in rows.len() as i64 + 1..=total {
                final_id = insert(
                    conn,
                    job_id,
                    seq,
                    if seq == 1 { "initial" } else { "retry" },
                    &target,
                    "running",
                    None,
                    "",
                    None,
                    "",
                )?;
                if seq < total {
                    close(conn, final_id, "failed", Some("transient"))?;
                }
            }
            final_id
        };
        let outcome = AttemptOutcome {
            failure_kind: end.failure_kind.clone(),
            replay_safe: end.replay_safe.unwrap_or(false),
            model: end.model.clone(),
            duration_ms: end.duration_ms,
            tokens: end.tokens,
        };
        update_final(conn, final_id, state, Some(&target), &outcome)
    }

    /// Record the evidence for the job's open attempt: it streamed and ran no tool.
    pub fn mark_replay_safe(
        conn: &Transaction,
        job_id: &str,
        replay_safe: bool,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE attempts SET replay_safe=?1 WHERE job_id=?2 AND state='running'",
            params![i64::from(replay_safe), job_id],
        )?;
        Ok(())
    }

    /// The parsed steps of the job's latest attempt, or None.
    pub fn latest_steps(conn: &Connection, job_id: &str) -> Result<Option<Value>, StoreError> {
        let row = query_row(
            conn,
            "SELECT steps FROM attempts WHERE job_id=?1 ORDER BY seq DESC LIMIT 1",
            [job_id],
        )?;
        Ok(row.and_then(|row| parse_steps(row.get("steps").and_then(Value::as_str))))
    }

    /// Write `steps` to a running attempt. Return false when they are equal, and fail with `AttemptNotRunning` otherwise.
    pub fn update_steps(
        conn: &Transaction,
        attempt_id: i64,
        steps: &Value,
    ) -> Result<bool, StoreError> {
        let not_running = || StoreError::AttemptNotRunning(attempt_id.to_string());
        let row = query_row(
            conn,
            "SELECT state, steps FROM attempts WHERE id=?1",
            [attempt_id],
        )?;
        let Some(row) = row.filter(|row| text_of(row, "state") == "running") else {
            return Err(not_running());
        };
        let encoded =
            serde_json::to_string(steps).map_err(|error| StoreError::Invalid(error.to_string()))?;
        if let Some(stored) = row.get("steps").and_then(Value::as_str)
            && (stored == encoded || parse_steps(Some(stored)).as_ref() == Some(steps))
        {
            return Ok(false);
        }
        let changed = conn.execute(
            "UPDATE attempts SET steps=?1 WHERE id=?2 AND state='running'",
            params![encoded, attempt_id],
        )?;
        if changed != 1 {
            return Err(not_running());
        }
        Ok(true)
    }

    pub fn close_running(conn: &Transaction, job_id: &str, state: &str) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE attempts SET state=?1, finished_at=?2 WHERE job_id=?3 AND state='running'",
            params![state, utc_now(), job_id],
        )?;
        Ok(())
    }

    fn close(
        conn: &Connection,
        attempt_id: i64,
        state: &str,
        failure_kind: Option<&str>,
    ) -> Result<(), StoreError> {
        conn.execute(
            "UPDATE attempts SET state=?1, failure_kind=?2, finished_at=?3 WHERE id=?4",
            params![state, failure_kind, utc_now(), attempt_id],
        )?;
        Ok(())
    }

    /// The final `UPDATE` of an attempt: with `target` it also sets the target, as `finish_job_attempts` does.
    fn update_final(
        conn: &Connection,
        attempt_id: i64,
        state: &str,
        target: Option<&str>,
        outcome: &AttemptOutcome,
    ) -> Result<(), StoreError> {
        let model = (!outcome.model.is_empty()).then_some(outcome.model.as_str());
        let mut values: Vec<SqlValue> = vec![
            SqlValue::Text(state.to_owned()),
            outcome
                .failure_kind
                .as_deref()
                .map_or(SqlValue::Null, |kind| SqlValue::Text(kind.to_owned())),
        ];
        let target_sql = if let Some(target) = target {
            values.push(SqlValue::Text(target.to_owned()));
            "target=?, "
        } else {
            ""
        };
        values.push(sql_text(model));
        values.push(SqlValue::Text(utc_now()));
        values.push(sql_int(outcome.duration_ms));
        values.push(SqlValue::Integer(i64::from(outcome.replay_safe)));
        values.extend(token_params(&outcome.tokens));
        values.push(SqlValue::Integer(attempt_id));
        let sql = format!(
            "UPDATE attempts SET state=?, failure_kind=?, {target_sql}model=?, finished_at=?, duration_ms=?, replay_safe=?, \
             tok_context_used=?, tok_context_window=?, tok_input=?, tok_output=?, tok_cache_read=?, tok_cache_write=? \
             WHERE id=?"
        );
        conn.execute(&sql, params_from_iter(values))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        conn: &Connection,
        job_id: &str,
        seq: i64,
        reason: &str,
        target: &str,
        state: &str,
        model: Option<&str>,
        reasoning: &str,
        new_session: Option<bool>,
        backend_session_id: &str,
    ) -> Result<i64, StoreError> {
        let plan = query_row(conn, "SELECT plan_json FROM jobs WHERE id=?1", [job_id])?;
        let backend = plan.map_or_else(String::new, |plan| {
            backend_for_target(text_of(&plan, "plan_json"), target)
        });
        conn.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, backend, model, reasoning, state, started_at, new_session, \
             backend_session_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                job_id,
                seq,
                reason,
                target,
                backend,
                model,
                reasoning,
                state,
                utc_now(),
                new_session.map(i64::from),
                (!backend_session_id.is_empty()).then_some(backend_session_id),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }
}

pub async fn for_job(db: &Database, job_id: &str) -> Result<Vec<Row>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::for_job(conn, &job_id)).await
}

pub async fn counts_by_reason(
    db: &Database,
    since: &str,
) -> Result<IndexMap<String, i64>, StoreError> {
    let since = since.to_owned();
    super::read(db, move |conn| sync::counts_by_reason(conn, &since)).await
}

pub async fn new_session_rows(
    db: &Database,
    since: &str,
    until: &str,
) -> Result<Vec<Row>, StoreError> {
    let (since, until) = (since.to_owned(), until.to_owned());
    super::read(db, move |conn| sync::new_session_rows(conn, &since, &until)).await
}

pub async fn begin(
    db: &Database,
    job_id: &str,
    target: &str,
    reasoning: &str,
) -> Result<i64, StoreError> {
    let (job_id, target, reasoning) = (job_id.to_owned(), target.to_owned(), reasoning.to_owned());
    super::write(db, move |conn| {
        sync::begin(conn, &job_id, &target, &reasoning)
    })
    .await
}

pub async fn begin_with_reason(
    db: &Database,
    job_id: &str,
    target: &str,
    reason: &str,
    reasoning: &str,
    new_session: Option<bool>,
    backend_session_id: &str,
) -> Result<i64, StoreError> {
    let (job_id, target, reason, reasoning, backend_session_id) = (
        job_id.to_owned(),
        target.to_owned(),
        reason.to_owned(),
        reasoning.to_owned(),
        backend_session_id.to_owned(),
    );
    super::write(db, move |conn| {
        sync::begin_with_reason(
            conn,
            &job_id,
            &target,
            &reason,
            &reasoning,
            new_session,
            &backend_session_id,
        )
    })
    .await
}

pub async fn record_session(
    db: &Database,
    attempt_id: i64,
    backend_session_id: &str,
) -> Result<(), StoreError> {
    let backend_session_id = backend_session_id.to_owned();
    super::write(db, move |conn| {
        sync::record_session(conn, attempt_id, &backend_session_id)
    })
    .await
}

pub async fn begin_host(db: &Database, job_id: &str, model: &str) -> Result<i64, StoreError> {
    let (job_id, model) = (job_id.to_owned(), model.to_owned());
    super::write(db, move |conn| sync::begin_host(conn, &job_id, &model)).await
}

pub async fn finish(
    db: &Database,
    attempt_id: i64,
    state: &str,
    outcome: AttemptOutcome,
) -> Result<(), StoreError> {
    let state = state.to_owned();
    super::write(db, move |conn| {
        sync::finish(conn, attempt_id, &state, &outcome)
    })
    .await
}

pub async fn finish_job_attempts(
    db: &Database,
    job_id: &str,
    state: &str,
    end: JobAttemptsEnd,
) -> Result<(), StoreError> {
    let (job_id, state) = (job_id.to_owned(), state.to_owned());
    super::write(db, move |conn| {
        sync::finish_job_attempts(conn, &job_id, &state, &end)
    })
    .await
}

pub async fn mark_replay_safe(
    db: &Database,
    job_id: &str,
    replay_safe: bool,
) -> Result<(), StoreError> {
    let job_id = job_id.to_owned();
    super::write(db, move |conn| {
        sync::mark_replay_safe(conn, &job_id, replay_safe)
    })
    .await
}

pub async fn latest_steps(db: &Database, job_id: &str) -> Result<Option<Value>, StoreError> {
    let job_id = job_id.to_owned();
    super::read(db, move |conn| sync::latest_steps(conn, &job_id)).await
}

pub async fn update_steps(
    db: &Database,
    attempt_id: i64,
    steps: Value,
) -> Result<bool, StoreError> {
    super::write(db, move |conn| sync::update_steps(conn, attempt_id, &steps)).await
}

pub async fn close_running(db: &Database, job_id: &str, state: &str) -> Result<(), StoreError> {
    let (job_id, state) = (job_id.to_owned(), state.to_owned());
    super::write(db, move |conn| sync::close_running(conn, &job_id, &state)).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::jobs::{self, FinishJob};
    use super::super::testing::{add_job, count, db_with_project, sql};
    use super::*;

    async fn job_db(dir: &tempfile::TempDir) -> Database {
        let db = db_with_project(dir).await;
        add_job(&db, "j").await;
        db
    }

    fn text(row: &Row, key: &str) -> String {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or("<null>")
            .to_owned()
    }

    #[tokio::test]
    async fn a_new_target_after_an_open_attempt_is_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        let first = begin(&db, "j", "t1", "").await.unwrap();
        assert_eq!(begin(&db, "j", "t1", "").await.unwrap(), first);
        begin(&db, "j", "t2", "").await.unwrap();
        let rows = for_job(&db, "j").await.unwrap();
        let shape: Vec<(String, String, String)> = rows
            .iter()
            .map(|row| (text(row, "target"), text(row, "reason"), text(row, "state")))
            .collect();
        assert_eq!(
            shape,
            [
                ("t1".to_owned(), "initial".to_owned(), "failed".to_owned()),
                ("t2".to_owned(), "fallback".to_owned(), "running".to_owned())
            ]
        );
        assert_eq!(rows[0]["failure_kind"], json!("transient"));
    }

    #[tokio::test]
    async fn the_same_target_after_a_closed_attempt_is_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        let first = begin(&db, "j", "t1", "").await.unwrap();
        finish(
            &db,
            first,
            "failed",
            AttemptOutcome {
                failure_kind: Some("transient".to_owned()),
                ..AttemptOutcome::default()
            },
        )
        .await
        .unwrap();
        begin(&db, "j", "t1", "low").await.unwrap();
        let rows = for_job(&db, "j").await.unwrap();
        assert_eq!(
            (
                text(&rows[1], "reason"),
                text(&rows[1], "reasoning"),
                rows[1]["seq"].clone()
            ),
            ("retry".to_owned(), "low".to_owned(), json!(2))
        );
    }

    #[tokio::test]
    async fn attempt_seq_is_unique_per_job() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        begin(&db, "j", "t1", "").await.unwrap();
        let error = db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO attempts(job_id, seq, reason, target, state, started_at) VALUES ('j', 1, 'retry', 't', 'running', 'x')",
                    [],
                )
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UNIQUE"), "{error}");
    }

    #[tokio::test]
    async fn the_attempt_backend_comes_from_the_job_plan() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        sql(&db, r#"UPDATE jobs SET plan_json='{"targets": [{"id": "t1", "backend": "codex"}]}' WHERE id='j'"#).await;
        begin(&db, "j", "t1", "").await.unwrap();
        begin(&db, "j", "unknown", "").await.unwrap();
        let backends: Vec<String> = for_job(&db, "j")
            .await
            .unwrap()
            .iter()
            .map(|row| text(row, "backend"))
            .collect();
        assert_eq!(backends, ["codex", ""]);
    }

    #[test]
    fn the_backend_of_a_target_reads_only_the_expected_plan_shapes() {
        let plan = |value: Value| value.to_string();
        let targets = json!({"targets": [{"id": "a"}, {"id": "a", "backend": "late"}, {"id": "b", "backend": 5}, {"id": "c", "backend": "x"}, 3]});
        assert_eq!(backend_for_target(&plan(targets.clone()), "c"), "x");
        assert_eq!(backend_for_target(&plan(targets.clone()), "a"), "");
        assert_eq!(backend_for_target(&plan(targets), "b"), "");
        for odd in ["", "not json", "[]", "5", r#"{"targets": "x"}"#, r#"{}"#] {
            assert_eq!(backend_for_target(odd, "a"), "", "{odd}");
        }
    }

    #[tokio::test]
    async fn begin_with_reason_stores_the_new_session_flag() {
        for (new_session, stored) in [
            (Some(true), json!(1)),
            (Some(false), json!(0)),
            (None, Value::Null),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = job_db(&dir).await;
            begin_with_reason(&db, "j", "t1", "initial", "", new_session, "")
                .await
                .unwrap();
            assert_eq!(for_job(&db, "j").await.unwrap()[0]["new_session"], stored);
        }
    }

    #[tokio::test]
    async fn attempts_record_the_worker_session_and_keep_it_out_of_the_wait_format() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        let first = begin_with_reason(&db, "j", "t1", "initial", "", None, "")
            .await
            .unwrap();
        record_session(&db, first, "").await.unwrap();
        begin_with_reason(&db, "j", "t1", "resume", "", None, "sess-1")
            .await
            .unwrap();
        let ids = |rows: &[Row]| {
            rows.iter()
                .map(|row| row["backend_session_id"].clone())
                .collect::<Vec<_>>()
        };
        let rows = for_job(&db, "j").await.unwrap();
        assert_eq!(ids(&rows), [Value::Null, json!("sess-1")]);
        record_session(&db, first, "sess-0").await.unwrap();
        let rows = for_job(&db, "j").await.unwrap();
        assert_eq!(ids(&rows), [json!("sess-0"), json!("sess-1")]);
        assert!(!serialize(&rows[0]).contains_key("backend_session_id"));
        assert_eq!(latest_session(&rows).as_deref(), Some("sess-1"));
        let partial: Vec<Row> = vec![
            json!({"backend_session_id": "a"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"backend_session_id": null})
                .as_object()
                .unwrap()
                .clone(),
        ];
        assert_eq!(latest_session(&partial).as_deref(), Some("a"));
        assert_eq!(latest_session(&[]), None);
    }

    #[tokio::test]
    async fn padding_and_plain_begin_rows_keep_new_session_null() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        begin(&db, "j", "t1", "").await.unwrap();
        let args = FinishJob {
            result: "ok".to_owned(),
            target: "t1".to_owned(),
            attempts: Some(3),
            replay_safe: Some(true),
            ..FinishJob::default()
        };
        jobs::finish(&db, "j", "succeeded", args).await.unwrap();
        let flags: Vec<Value> = for_job(&db, "j")
            .await
            .unwrap()
            .iter()
            .map(|row| row["new_session"].clone())
            .collect();
        assert_eq!(flags, [Value::Null, Value::Null, Value::Null]);
    }

    #[tokio::test]
    async fn earlier_attempts_default_to_not_replay_safe_and_keep_recorded_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        begin(&db, "j", "t1", "").await.unwrap();
        mark_replay_safe(&db, "j", true).await.unwrap();
        begin(&db, "j", "t2", "").await.unwrap();
        begin(&db, "j", "t3", "").await.unwrap();
        let args = FinishJob {
            result: "ok".to_owned(),
            target: "t3".to_owned(),
            attempts: Some(5),
            replay_safe: Some(true),
            ..FinishJob::default()
        };
        jobs::finish(&db, "j", "succeeded", args).await.unwrap();
        let shape: Vec<(Value, String, Value)> = for_job(&db, "j")
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["seq"].clone(),
                    text(row, "target"),
                    row["replay_safe"].clone(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (json!(1), "t1".to_owned(), json!(1)),
                (json!(2), "t2".to_owned(), json!(0)),
                (json!(3), "t3".to_owned(), json!(0)),
                (json!(4), "t3".to_owned(), json!(0)),
                (json!(5), "t3".to_owned(), json!(1)),
            ]
        );
    }

    #[tokio::test]
    async fn finishing_an_attempt_records_its_outcome_and_expires_its_open_questions_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        add_job(&db, "b").await;
        for id in ["j", "b"] {
            jobs::start(&db, id).await.unwrap();
        }
        let first = begin_with_reason(&db, "j", "t1", "initial", "", None, "")
            .await
            .unwrap();
        begin_with_reason(&db, "b", "t1", "initial", "", None, "")
            .await
            .unwrap();
        let expiring = questions::ask_if_none_open(&db, "j", "which file?", None)
            .await
            .unwrap()
            .unwrap();
        let other = questions::ask_if_none_open(&db, "b", "which dir?", None)
            .await
            .unwrap()
            .unwrap();
        assert!(questions::asked_during(&db, first).await.unwrap());
        let outcome = AttemptOutcome {
            failure_kind: Some("transient".to_owned()),
            replay_safe: true,
            model: "m".to_owned(),
            duration_ms: Some(7),
            tokens: Tokens {
                input: Some(3),
                ..Tokens::default()
            },
        };
        finish(&db, first, "failed", outcome).await.unwrap();
        assert_eq!(
            text(
                &questions::get(&db, expiring).await.unwrap().unwrap(),
                "state"
            ),
            "expired"
        );
        assert_eq!(
            text(&questions::get(&db, other).await.unwrap().unwrap(), "state"),
            "open"
        );
        let row = &for_job(&db, "j").await.unwrap()[0];
        assert_eq!(
            [
                &row["state"],
                &row["failure_kind"],
                &row["model"],
                &row["duration_ms"],
                &row["replay_safe"],
                &row["tok_input"]
            ],
            [
                &json!("failed"),
                &json!("transient"),
                &json!("m"),
                &json!(7),
                &json!(1),
                &json!(3)
            ]
        );
        assert!(!text(row, "finished_at").is_empty());
    }

    #[tokio::test]
    async fn finishing_an_attempt_keeps_its_answered_questions() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        let attempt = begin_with_reason(&db, "j", "t1", "initial", "", None, "")
            .await
            .unwrap();
        let question = questions::ask_if_none_open(&db, "j", "proceed?", None)
            .await
            .unwrap()
            .unwrap();
        assert!(
            questions::answer(&db, question, "yes", "coordinator")
                .await
                .unwrap()
        );
        finish(&db, attempt, "failed", AttemptOutcome::default())
            .await
            .unwrap();
        assert_eq!(
            text(
                &questions::get(&db, question).await.unwrap().unwrap(),
                "state"
            ),
            "answered"
        );
    }

    #[tokio::test]
    async fn steps_update_only_on_a_running_attempt_and_report_equal_steps() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        jobs::start(&db, "j").await.unwrap();
        let attempt = begin(&db, "j", "t1", "").await.unwrap();
        assert_eq!(latest_steps(&db, "j").await.unwrap(), None);
        let steps = json!([{"title": "caf\u{e9}", "status": "done"}]);
        assert!(update_steps(&db, attempt, steps.clone()).await.unwrap());
        assert!(!update_steps(&db, attempt, steps.clone()).await.unwrap());
        let raw = &for_job(&db, "j").await.unwrap()[0]["steps"];
        assert_eq!(
            raw,
            &json!("[{\"title\":\"caf\u{e9}\",\"status\":\"done\"}]")
        );
        assert_eq!(latest_steps(&db, "j").await.unwrap(), Some(steps));
        assert!(update_steps(&db, attempt, json!([])).await.unwrap());
        finish(&db, attempt, "failed", AttemptOutcome::default())
            .await
            .unwrap();
        for id in [attempt, 999] {
            let error = update_steps(&db, id, json!([])).await.unwrap_err();
            assert!(
                matches!(error, StoreError::AttemptNotRunning(ref text) if *text == id.to_string()),
                "{error}"
            );
        }
    }

    #[test]
    fn stored_steps_decode_only_when_they_are_a_list() {
        assert_eq!(parse_steps(None), None);
        assert_eq!(parse_steps(Some("not json")), None);
        assert_eq!(parse_steps(Some("{}")), None);
        assert_eq!(
            parse_steps(Some(r#"[{"a":"b"}]"#)),
            Some(json!([{"a": "b"}]))
        );
    }

    #[tokio::test]
    async fn attempts_cascade_with_their_job_and_count_by_reason_skips_host_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let db = job_db(&dir).await;
        begin(&db, "j", "t1", "").await.unwrap();
        db.write(|tx| tx.execute("DELETE FROM jobs WHERE id='j'", []))
            .await
            .unwrap();
        assert!(for_job(&db, "j").await.unwrap().is_empty());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM attempts").await, 0);

        let board = db
            .create_board("p", "wave", vec![json!({"number": 1})])
            .await
            .unwrap();
        jobs::create_host(
            &db,
            jobs::NewHostJob {
                job_id: "h".to_owned(),
                project_id: "p".to_owned(),
                agent: "worker".to_owned(),
                profile: "host".to_owned(),
                prompt: "x".to_owned(),
                plan_json: "{}".to_owned(),
                session: "s".to_owned(),
                board_id: board.id,
                phase: 1,
            },
        )
        .await
        .unwrap();
        begin_host(&db, "h", "sonnet").await.unwrap();
        add_job(&db, "d").await;
        begin_with_reason(&db, "d", "t1", "initial", "", Some(true), "")
            .await
            .unwrap();
        let counts = counts_by_reason(&db, "0000").await.unwrap();
        assert_eq!(counts.get("initial"), Some(&1));
        let rows = new_session_rows(&db, "0000", "9999").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                text(&rows[0], "target"),
                text(&rows[0], "agent"),
                text(&rows[0], "project_root")
            ),
            ("t1".to_owned(), "advise".to_owned(), "/p".to_owned())
        );
        let host = &for_job(&db, "h").await.unwrap()[0];
        assert_eq!(
            (
                text(host, "target"),
                text(host, "reason"),
                text(host, "model")
            ),
            ("host".to_owned(), "initial".to_owned(), "sonnet".to_owned())
        );
    }

    #[test]
    fn tokens_serialize_in_column_order() {
        let tokens = Tokens {
            context_used: Some(1),
            context_window: Some(2),
            input: Some(3),
            output: Some(4),
            cache_read: Some(5),
            cache_write: Some(6),
        };
        assert_eq!(
            tokens.values(),
            [Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)]
        );
        assert_eq!(
            TOKEN_COLUMNS.map(|(key, _)| key),
            [
                "context_used",
                "context_window",
                "input",
                "output",
                "cache_read",
                "cache_write"
            ]
        );
        let mut row = Row::new();
        for (index, (key, column)) in TOKEN_COLUMNS.iter().enumerate() {
            row.insert((*column).to_owned(), json!(index));
            assert!(!key.is_empty());
        }
        for key in SERIALIZED_KEYS {
            row.insert(key.to_owned(), json!(key));
        }
        row.insert("replay_safe".to_owned(), json!(1));
        let out = serialize(&row);
        assert_eq!(out["replay_safe"], json!(true));
        assert_eq!(
            out["tokens"],
            json!({"context_used": 0, "context_window": 1, "input": 2, "output": 3, "cache_read": 4, "cache_write": 5})
        );
        assert_eq!(out.keys().next().unwrap(), "seq");
    }
}
