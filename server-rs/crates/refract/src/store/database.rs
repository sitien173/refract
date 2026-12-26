//! `Database`, the store behind one object with a pool and the transcript directories.
//!
//! The open path, the async `read` and `write` entry points, and the facade methods of the Python class (projects,
//! jobs, attempts, questions, sessions, transcripts, retention, and target health). The board, post, checkpoint, and
//! workspace methods are in `database_boards.rs`. Every facade method calls the store module of the same topic.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use rusqlite::{Connection, Transaction};
use serde_json::{Map, Value};

pub use super::StoreError;
use super::attempts::{self, AttemptOutcome, Tokens};
use super::health::{self, FailureOptions, TargetHealth};
use super::jobs::{self, ActiveCounts, FinishJob, NewHostJob, NewJob, Pruned, SummaryFilter};
use super::pool::{DEFAULT_SIZE, Pool};
use super::schema::{self, posix};
use super::transcripts::Transcripts;
use super::{Row, int_of, query_row, questions, sessions, text_of};
use crate::models::{JobResult, JobState, JobView, ProjectView};

/// The SQLite store of one database file.
pub struct Database {
    path: PathBuf,
    results_dir: PathBuf,
    streams_dir: PathBuf,
    pool: Pool,
    transcripts: Transcripts,
}

impl Database {
    /// Make `path` a schema v12 database, migrating or retiring an older file, and open the connection pool.
    pub fn open(path: &Path) -> Result<Database, StoreError> {
        schema::initialize(path)?;
        let directory = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let pool = Pool::new(path, DEFAULT_SIZE)?;
        tracing::info!(
            event = "database.opened",
            database = %posix(path),
            "Database opened"
        );
        Ok(Database {
            path: path.to_path_buf(),
            transcripts: Transcripts::new(directory.join("streams"), directory.join("results")),
            results_dir: directory.join("results"),
            streams_dir: directory.join("streams"),
            pool,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The directory of the job result files, beside the database file.
    pub fn results_dir(&self) -> &Path {
        &self.results_dir
    }

    /// The directory of the job stream files, beside the database file.
    pub fn streams_dir(&self) -> &Path {
        &self.streams_dir
    }

    /// Run `f` on a reader connection.
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.pool.read(f).await
    }

    /// Run `f` in one transaction on the writer connection. It commits on Ok and rolls back on Err.
    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.pool.write(f).await
    }

    /// Finish the queued work and close every connection. Later calls return `StoreError::Closed`.
    pub fn close(&self) {
        self.pool.close();
        tracing::info!(event = "database.closed", "Database closed");
    }
}

/// The selection of a stored plan, or an empty map when the plan is not the expected shape.
fn plan_selection(plan_json: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(plan_json) {
        Ok(Value::Object(mut plan)) => match plan.remove("selection") {
            Some(Value::Object(selection)) => selection,
            _ => Map::new(),
        },
        _ => Map::new(),
    }
}

fn token_map(row: &Row) -> IndexMap<String, Option<i64>> {
    attempts::TOKEN_COLUMNS
        .iter()
        .map(|(key, column)| ((*key).to_owned(), int_of(row, column)))
        .collect()
}

fn optional_text(row: &Row, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn cell(row: &Row, key: &str) -> Value {
    row.get(key).cloned().unwrap_or(Value::Null)
}

/// A JSON integer, but not a float. A positive value of this form is a usable timeout.
fn is_integer(value: &Value) -> bool {
    matches!(value, Value::Number(number) if number.is_i64() || number.is_u64())
}

/// The input of `finish_fresh_job_success`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FreshSuccess {
    pub job_id: String,
    pub project_id: String,
    pub session: String,
    pub agent: String,
    pub target: String,
    pub target_key: String,
    pub backend_session_id: String,
    pub text: String,
    pub failure_kind: Option<String>,
    pub model: String,
    pub duration_ms: Option<i64>,
    pub tokens: Tokens,
    pub attempts: Option<i64>,
    pub replay_safe: Option<bool>,
}

fn project_view(row: &Row) -> ProjectView {
    ProjectView {
        id: text_of(row, "id").to_owned(),
        root: text_of(row, "root").to_owned(),
        created_at: text_of(row, "created_at").to_owned(),
    }
}

/// The facade methods of the Python `Database` class.
impl Database {
    /// The transcript files of this database.
    pub fn transcripts(&self) -> &Transcripts {
        &self.transcripts
    }

    pub fn stream_path(&self, job_id: &str) -> PathBuf {
        self.transcripts.stream_path(job_id)
    }

    pub fn result_path(&self, job_id: &str) -> PathBuf {
        self.transcripts.result_path(job_id)
    }

    // Projects

    pub async fn upsert_project(
        &self,
        project_id: &str,
        root: &str,
    ) -> Result<ProjectView, StoreError> {
        Ok(project_view(
            &jobs::upsert_project(self, project_id, root).await?,
        ))
    }

    pub async fn project(&self, project_id: &str) -> Result<Option<ProjectView>, StoreError> {
        Ok(jobs::get_project(self, project_id)
            .await?
            .as_ref()
            .map(project_view))
    }

    pub async fn projects(&self) -> Result<Vec<ProjectView>, StoreError> {
        Ok(jobs::list_projects(self)
            .await?
            .iter()
            .map(project_view)
            .collect())
    }

    // Jobs

    pub async fn create_job(&self, job: NewJob) -> Result<(), StoreError> {
        jobs::create(self, job).await
    }

    /// Write a running host job and its attempt 1 in one transaction. Return the attempt ID.
    ///
    /// The profile of a host job is `host`, whatever `job.profile` holds.
    pub async fn open_host_job(&self, job: NewHostJob, model: &str) -> Result<i64, StoreError> {
        let (job, model) = (
            NewHostJob {
                profile: "host".to_owned(),
                ..job
            },
            model.to_owned(),
        );
        super::write(self, move |conn| {
            jobs::sync::create_host(conn, &job)?;
            super::boards::sync::bind_host_job(
                conn,
                &job.board_id,
                job.phase,
                &job.role,
                &job.job_id,
            )?;
            attempts::sync::begin_host(conn, &job.job_id, &model)
        })
        .await
    }

    /// Finish a running host job. A `model` that is not empty replaces the alias. Return false when it is not a running
    /// host job.
    pub async fn finish_host_job(
        &self,
        job_id: &str,
        state: &str,
        text: &str,
        error: &str,
        model: &str,
    ) -> Result<bool, StoreError> {
        let changed = jobs::finish_host(self, job_id, state, text, error, model).await?;
        if changed {
            self.transcripts.write_result(job_id, text)?;
        }
        Ok(changed)
    }

    pub async fn queued_jobs(&self) -> Result<Vec<(String, String)>, StoreError> {
        jobs::queued(self).await
    }

    pub async fn active_job_counts(&self) -> Result<ActiveCounts, StoreError> {
        jobs::active_counts(self).await
    }

    /// Running jobs with parsed latest-attempt steps, ordered by start time then ID.
    pub async fn live_jobs(&self, limit: i64) -> Result<Vec<Row>, StoreError> {
        let mut rows = jobs::live(self, limit).await?;
        for row in &mut rows {
            let steps = attempts::parse_steps(row.get("steps").and_then(Value::as_str));
            row.insert("steps".to_owned(), steps.unwrap_or(Value::Null));
        }
        Ok(rows)
    }

    pub async fn job_record(&self, job_id: &str) -> Result<Option<Row>, StoreError> {
        jobs::record(self, job_id).await
    }

    /// Move a queued job to running. Return false when it is no longer queued.
    pub async fn start_job(&self, job_id: &str) -> Result<bool, StoreError> {
        jobs::start(self, job_id).await
    }

    pub async fn set_pgid(&self, job_id: &str, pgid: i64) -> Result<(), StoreError> {
        jobs::set_pgid(self, job_id, pgid).await
    }

    pub async fn set_job_dismissed(
        &self,
        job_id: &str,
        dismissed: bool,
    ) -> Result<&'static str, StoreError> {
        jobs::set_dismissed(self, job_id, dismissed).await
    }

    /// Open an attempt on `target` while the job runs.
    pub async fn record_job_target(&self, job_id: &str, target: &str) -> Result<(), StoreError> {
        let (job_id, target) = (job_id.to_owned(), target.to_owned());
        super::write(self, move |conn| {
            if job_state(conn, &job_id)?.as_deref() == Some("running") {
                attempts::sync::begin(conn, &job_id, &target, "")?;
            }
            Ok(())
        })
        .await
    }

    /// Open an attempt on `target` with the reason of the runner. None when the job is no longer running.
    pub async fn begin_attempt(
        &self,
        job_id: &str,
        target: &str,
        reason: &str,
        reasoning: &str,
        new_session: Option<bool>,
        backend_session_id: &str,
    ) -> Result<Option<i64>, StoreError> {
        let (job_id, target, reason, reasoning, backend_session_id) = (
            job_id.to_owned(),
            target.to_owned(),
            reason.to_owned(),
            reasoning.to_owned(),
            backend_session_id.to_owned(),
        );
        super::write(self, move |conn| {
            if job_state(conn, &job_id)?.as_deref() != Some("running") {
                return Ok(None);
            }
            attempts::sync::begin_with_reason(
                conn,
                &job_id,
                &target,
                &reason,
                &reasoning,
                new_session,
                &backend_session_id,
            )
            .map(Some)
        })
        .await
    }

    /// Store the worker CLI session that the attempt used. An empty ID changes nothing.
    pub async fn record_attempt_session(
        &self,
        attempt_id: i64,
        backend_session_id: &str,
    ) -> Result<(), StoreError> {
        attempts::record_session(self, attempt_id, backend_session_id).await
    }

    /// Close an attempt that the runner follows with another one.
    pub async fn finish_attempt(
        &self,
        attempt_id: i64,
        state: &str,
        outcome: AttemptOutcome,
    ) -> Result<(), StoreError> {
        attempts::finish(self, attempt_id, state, outcome).await
    }

    pub async fn attempt_asked_question(&self, attempt_id: i64) -> Result<bool, StoreError> {
        questions::asked_during(self, attempt_id).await
    }

    /// Persist `steps` on a running attempt. Return false when they are equal, and fail with `AttemptNotRunning` otherwise.
    pub async fn update_attempt_steps(
        &self,
        attempt_id: i64,
        steps: Value,
    ) -> Result<bool, StoreError> {
        attempts::update_steps(self, attempt_id, steps).await
    }

    /// The parsed steps of the latest attempt of the job, or None.
    pub async fn job_steps(&self, job_id: &str) -> Result<Option<Value>, StoreError> {
        attempts::latest_steps(self, job_id).await
    }

    /// Record whether the open attempt of the job streamed and ran no tool.
    pub async fn mark_attempt_replay_safe(
        &self,
        job_id: &str,
        replay_safe: bool,
    ) -> Result<(), StoreError> {
        attempts::mark_replay_safe(self, job_id, replay_safe).await
    }

    /// Finish the job. Return whether this call moved it out of a non-terminal state.
    pub async fn finish_job(
        &self,
        job_id: &str,
        state: &str,
        finish: FinishJob,
    ) -> Result<bool, StoreError> {
        let text = finish.result.clone();
        let changed = jobs::finish(self, job_id, state, finish).await?;
        if changed {
            self.transcripts.write_result(job_id, &text)?;
        }
        Ok(changed)
    }

    /// Finish a job as succeeded and replace the backend sessions of its route, in one transaction.
    pub async fn finish_fresh_job_success(
        &self,
        success: FreshSuccess,
    ) -> Result<bool, StoreError> {
        let job_id = success.job_id.clone();
        let text = success.text.clone();
        let changed = super::write(self, move |conn| {
            let finish = FinishJob {
                result: success.text,
                target: success.target,
                failure_kind: success.failure_kind,
                model: success.model,
                duration_ms: success.duration_ms,
                tokens: success.tokens,
                attempts: success.attempts,
                replay_safe: success.replay_safe,
                ..FinishJob::default()
            };
            let changed = jobs::sync::finish(conn, &success.job_id, "succeeded", &finish)?;
            if changed {
                sessions::sync::store_backend_session(
                    conn,
                    &success.project_id,
                    &success.session,
                    &success.agent,
                    &success.target_key,
                    &success.backend_session_id,
                    true,
                )?;
            }
            Ok(changed)
        })
        .await?;
        if changed {
            self.transcripts.write_result(&job_id, &text)?;
        }
        Ok(changed)
    }

    // Questions

    /// Open a question. None when the job already has one open. Fails with `JobNotRunning` unless the job is running.
    pub async fn ask_question(&self, job_id: &str, text: &str) -> Result<Option<i64>, StoreError> {
        questions::ask_if_none_open(self, job_id, text, None).await
    }

    pub async fn question(&self, question_id: i64) -> Result<Option<Row>, StoreError> {
        questions::get(self, question_id).await
    }

    pub async fn open_question(&self, job_id: &str) -> Result<Option<Row>, StoreError> {
        Ok(questions::open_for_job(self, job_id)
            .await?
            .into_iter()
            .next())
    }

    /// Answer an open question. A board job gets an `answer` post, written by `author_kind`, in the same transaction.
    pub async fn answer_question(
        &self,
        question_id: i64,
        text: &str,
        author_kind: &str,
    ) -> Result<bool, StoreError> {
        questions::answer(self, question_id, text, author_kind).await
    }

    pub async fn expire_question(&self, question_id: i64) -> Result<bool, StoreError> {
        questions::expire(self, question_id).await
    }

    /// Read each job and whether it has an open question.
    pub async fn wait_snapshot(
        &self,
        job_ids: &[String],
    ) -> Result<Vec<(Option<JobView>, bool)>, StoreError> {
        let mut snapshot = Vec::with_capacity(job_ids.len());
        for job_id in job_ids {
            let view = self.job(job_id).await?;
            snapshot.push((view, self.open_question(job_id).await?.is_some()));
        }
        Ok(snapshot)
    }

    pub async fn interrupt_active_jobs(&self) -> Result<Vec<Row>, StoreError> {
        jobs::interrupt_running(self).await
    }

    pub async fn job_attempts(&self, job_id: &str) -> Result<Vec<Row>, StoreError> {
        attempts::for_job(self, job_id).await
    }

    pub async fn job(&self, job_id: &str) -> Result<Option<JobView>, StoreError> {
        match self.job_record(job_id).await? {
            Some(row) => self.job_view(&row).map(Some),
            None => Ok(None),
        }
    }

    pub async fn jobs(&self, project_id: &str) -> Result<Vec<JobView>, StoreError> {
        jobs::for_project(self, project_id)
            .await?
            .iter()
            .map(|row| self.job_view(row))
            .collect()
    }

    /// The active job records, the newest terminal records, and the count of older terminal jobs.
    pub async fn job_overview(
        &self,
        project_id: &str,
        recent_limit: i64,
    ) -> Result<(Vec<Row>, Vec<Row>, i64), StoreError> {
        jobs::overview(self, project_id, recent_limit).await
    }

    /// True when a queued or running job of the project runs in the checkout.
    pub async fn checkout_job_active(&self, project_id: &str) -> Result<bool, StoreError> {
        jobs::checkout_active(self, project_id).await
    }

    /// The result text of a job row: empty after content pruning, else the stored result, else the result file.
    fn result_text(&self, row: &Row) -> Result<String, StoreError> {
        if int_of(row, "content_pruned").unwrap_or(0) != 0 {
            return Ok(String::new());
        }
        if let Some(Value::String(result)) = row.get("result") {
            return Ok(result.clone());
        }
        match std::fs::read_to_string(self.result_path(text_of(row, "id"))) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            other => Ok(other?),
        }
    }

    /// The job as the API returns it. It reads the result file when the row has no stored result.
    pub fn job_view(&self, row: &Row) -> Result<JobView, StoreError> {
        let result = JobResult {
            text: self.result_text(row)?,
            error: text_of(row, "error").to_owned(),
            failure_kind: optional_text(row, "failure_kind"),
            model: optional_text(row, "model"),
            duration_ms: int_of(row, "duration_ms"),
            tokens: Some(token_map(row)),
            next_target: Some(text_of(row, "next_target").to_owned())
                .filter(|target| !target.is_empty()),
        };
        let state = text_of(row, "state")
            .parse::<JobState>()
            .map_err(|error| StoreError::Invalid(error.to_string()))?;
        let reasoning = match plan_selection(text_of(row, "plan_json")).get("reasoning") {
            Some(Value::String(reasoning)) => reasoning.clone(),
            _ => String::new(),
        };
        Ok(JobView {
            id: text_of(row, "id").to_owned(),
            project_id: text_of(row, "project_id").to_owned(),
            agent: text_of(row, "agent").to_owned(),
            profile: text_of(row, "profile").to_owned(),
            state,
            session: text_of(row, "session").to_owned(),
            target_id: text_of(row, "target").to_owned(),
            from_job: text_of(row, "from_job").to_owned(),
            created_at: text_of(row, "created_at").to_owned(),
            updated_at: text_of(row, "updated_at").to_owned(),
            result,
            reasoning,
            board_id: optional_text(row, "board_id"),
            phase: int_of(row, "phase"),
        })
    }

    pub async fn job_summaries(
        &self,
        filter: SummaryFilter,
    ) -> Result<(Vec<Row>, Option<String>), StoreError> {
        jobs::summaries(self, filter).await
    }

    pub async fn job_filter_options(&self) -> Result<Row, StoreError> {
        jobs::filter_options(self).await
    }

    /// The active jobs with the timeout of their plan. A timeout that is not a positive integer reads as 0.
    pub async fn active_overview_jobs(&self) -> Result<Vec<Row>, StoreError> {
        let mut rows = jobs::active_overview(self).await?;
        for row in &mut rows {
            let selection = plan_selection(text_of(row, "plan_json"));
            let timeout = match selection.get("timeout_s") {
                Some(value)
                    if is_integer(value) && value.as_f64().is_some_and(|number| number > 0.0) =>
                {
                    value.clone()
                }
                _ => Value::from(0),
            };
            row.shift_remove("plan_json");
            row.insert("timeout_s".to_owned(), timeout);
        }
        Ok(rows)
    }

    pub async fn recent_failures(
        &self,
        since: &str,
        limit: i64,
    ) -> Result<(i64, Vec<Row>), StoreError> {
        jobs::recent_failures(self, since, limit).await
    }

    /// The dashboard detail of one job: the row, its result, its attempts, and the fields of its stored plan.
    pub async fn job_detail(&self, job_id: &str) -> Result<Option<Row>, StoreError> {
        let Some(row) = jobs::detail(self, job_id).await? else {
            return Ok(None);
        };
        let mut result = Row::new();
        result.insert("text".to_owned(), Value::from(self.result_text(&row)?));
        for key in ["error", "failure_kind", "model", "duration_ms"] {
            result.insert(key.to_owned(), cell(&row, key));
        }
        let tokens: Map<String, Value> = attempts::TOKEN_COLUMNS
            .iter()
            .map(|(key, column)| ((*key).to_owned(), cell(&row, column)))
            .collect();
        result.insert("tokens".to_owned(), Value::Object(tokens));
        let selection = plan_selection(text_of(&row, "plan_json"));
        // The dashboard adds the worker CLI session to the attempt format of MCP `wait`.
        let attempt_list: Vec<Row> = attempts::for_job(self, job_id)
            .await?
            .iter()
            .map(|item| {
                let mut serialized = attempts::serialize(item);
                serialized.insert(
                    "backend_session_id".to_owned(),
                    cell(item, "backend_session_id"),
                );
                serialized
            })
            .collect();
        let mut detail = Row::new();
        for key in [
            "id",
            "state",
            "project_id",
            "project_root",
            "agent",
            "profile",
            "target",
            "session",
            "failure_kind",
            "created_at",
            "updated_at",
            "started_at",
            "finished_at",
            "prompt",
            "from_job",
        ] {
            detail.insert(key.to_owned(), cell(&row, key));
        }
        detail.insert("result".to_owned(), Value::Object(result));
        detail.insert(
            "dismissed".to_owned(),
            Value::Bool(int_of(&row, "dismissed").unwrap_or(0) != 0),
        );
        detail.insert("title".to_owned(), cell(&row, "title"));
        detail.insert(
            "host".to_owned(),
            Value::Bool(text_of(&row, "owner") == "host"),
        );
        let steps = attempts::parse_steps(row.get("steps").and_then(Value::as_str));
        detail.insert("steps".to_owned(), steps.unwrap_or(Value::Null));
        let timeout = selection
            .get("timeout_s")
            .filter(|value| is_integer(value))
            .cloned();
        detail.insert("timeout_s".to_owned(), timeout.unwrap_or(Value::Null));
        let count = match selection.get("targets") {
            Some(Value::Array(targets)) => Value::from(targets.len()),
            _ => Value::Null,
        };
        detail.insert("target_count".to_owned(), count);
        let reasoning = match selection.get("reasoning") {
            Some(Value::String(reasoning)) => reasoning.clone(),
            _ => String::new(),
        };
        detail.insert("reasoning".to_owned(), Value::from(reasoning));
        detail.insert(
            "effective_reasoning".to_owned(),
            Value::from(text_of(&row, "effective_reasoning")),
        );
        let session = attempts::latest_session(&attempt_list);
        detail.insert(
            "attempts".to_owned(),
            Value::Array(attempt_list.into_iter().map(Value::Object).collect()),
        );
        detail.insert(
            "backend_session_id".to_owned(),
            session.map_or(Value::Null, Value::from),
        );
        Ok(Some(detail))
    }

    // Retention

    /// Delete jobs last updated before `rows_before`. Drop the prompt, the result, and the files of those before `content_before`.
    pub async fn prune_retention(
        &self,
        content_before: &str,
        rows_before: &str,
    ) -> Result<Pruned, StoreError> {
        let transcripts = self.transcripts.clone();
        jobs::prune(self, content_before, rows_before, move |job_id| {
            transcripts.remove(job_id)
        })
        .await
    }

    // Transcripts

    /// Append events as JSON lines. The seq of an event is its line number.
    pub async fn append_stream(&self, job_id: &str, events: Vec<Value>) -> Result<(), StoreError> {
        self.transcripts.append(self, job_id, events).await
    }

    /// The committed events after line `after`, the last seq, whether more are committed, and whether the file exists.
    pub async fn read_stream(
        &self,
        job_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<(Vec<Row>, i64, bool, bool), StoreError> {
        let (events, last, more) = self.transcripts.read(self, job_id, after, limit).await?;
        Ok((events, last, more, self.stream_path(job_id).exists()))
    }

    /// Up to the last `limit` committed events of the job, oldest first.
    pub async fn tail_stream(
        &self,
        job_id: &str,
        limit: i64,
        committed: Option<i64>,
    ) -> Result<Vec<Row>, StoreError> {
        self.transcripts.tail(self, job_id, limit, committed).await
    }

    // Sessions

    pub async fn sticky_target(
        &self,
        project_id: &str,
        session: &str,
        agent: &str,
    ) -> Result<String, StoreError> {
        sessions::sticky_target(self, project_id, session, agent).await
    }

    pub async fn session(
        &self,
        project_id: &str,
        session: &str,
        agent: &str,
        target_key: &str,
    ) -> Result<String, StoreError> {
        sessions::backend_session(self, project_id, session, agent, target_key).await
    }

    pub async fn store_session(
        &self,
        project_id: &str,
        session: &str,
        agent: &str,
        target_key: &str,
        backend_session_id: &str,
    ) -> Result<(), StoreError> {
        sessions::store_backend_session(
            self,
            project_id,
            session,
            agent,
            target_key,
            backend_session_id,
            false,
        )
        .await
    }

    // Target health

    pub async fn target_health(&self, target_id: &str) -> Result<TargetHealth, StoreError> {
        let target_id = target_id.to_owned();
        self.read(move |conn| health::get(conn, &target_id)).await
    }

    pub async fn claim_target_probe(
        &self,
        target_id: &str,
        job_id: &str,
        now: &str,
    ) -> Result<bool, StoreError> {
        let (target_id, job_id, now) = (target_id.to_owned(), job_id.to_owned(), now.to_owned());
        self.write(move |tx| health::claim_probe(tx, &target_id, &job_id, &now))
            .await
    }

    /// Release the probe of the target. A non-empty `job_id` releases it only when that job holds it.
    pub async fn release_target_probe(
        &self,
        target_id: &str,
        job_id: &str,
    ) -> Result<(), StoreError> {
        let (target_id, job_id) = (target_id.to_owned(), job_id.to_owned());
        self.write(move |tx| health::release_probe(tx, &target_id, &job_id))
            .await
    }

    pub async fn reset_orphaned_target_probes(
        &self,
        now: Option<&str>,
    ) -> Result<usize, StoreError> {
        let now = now.map(str::to_owned);
        self.write(move |tx| health::reset_orphaned_probes(tx, now.as_deref()))
            .await
    }

    pub async fn record_target_success(
        &self,
        target_id: &str,
        base_cooldown_s: i64,
        job_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let (target_id, job_id) = (target_id.to_owned(), job_id.map(str::to_owned));
        self.write(move |tx| {
            health::record_success(tx, &target_id, base_cooldown_s, job_id.as_deref())
        })
        .await
    }

    /// Record a failure and return the new count of consecutive failures.
    pub async fn record_target_failure(
        &self,
        target_id: &str,
        circuit_open_until: &str,
        options: FailureOptions<'_>,
    ) -> Result<i64, StoreError> {
        let (target_id, circuit_open_until) = (target_id.to_owned(), circuit_open_until.to_owned());
        let job_id = options.job_id.map(str::to_owned);
        let (threshold, base_cooldown_s, max_cooldown_s) = (
            options.threshold,
            options.base_cooldown_s,
            options.max_cooldown_s,
        );
        let (failed_probe, immediate) = (options.failed_probe, options.immediate);
        self.write(move |tx| {
            let options = FailureOptions {
                threshold,
                base_cooldown_s,
                max_cooldown_s,
                failed_probe,
                immediate,
                job_id: job_id.as_deref(),
            };
            health::record_failure(tx, &target_id, &circuit_open_until, &options)
        })
        .await
    }
}

/// The state of a job inside a transaction, or None when it does not exist.
fn job_state(conn: &Connection, job_id: &str) -> Result<Option<String>, StoreError> {
    Ok(
        query_row(conn, "SELECT state FROM jobs WHERE id=?1", [job_id])?
            .and_then(|row| optional_text(&row, "state")),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::super::schema::SCHEMA_VERSION;
    use super::super::schema::testing::{backup_names, make_legacy, tables};
    use super::*;

    fn open(dir: &tempfile::TempDir) -> Database {
        Database::open(&dir.path().join("refract.db")).unwrap()
    }

    async fn scalar(db: &Database, sql: &'static str) -> i64 {
        db.read(move |connection| connection.query_row(sql, [], |row| row.get(0)))
            .await
            .unwrap()
    }

    async fn job_and_session(db: &Database) -> Result<String, StoreError> {
        db.read(|c| {
            c.query_row(
                "SELECT (SELECT state FROM jobs WHERE id='j') || '|' || (SELECT result IS NULL FROM jobs WHERE id='j') \
                 || '|' || (SELECT backend_session_id FROM backend_sessions)",
                [],
                |row| row.get::<_, String>(0),
            )
        })
        .await
    }

    #[tokio::test]
    async fn a_fresh_database_is_schema_v12_with_foreign_keys_and_wal() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        assert_eq!(scalar(&db, "PRAGMA user_version").await, SCHEMA_VERSION);
        assert_eq!(scalar(&db, "PRAGMA foreign_keys").await, 1);
        let mode: String = db
            .read(|c| c.query_row("PRAGMA journal_mode", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(db.path(), dir.path().join("refract.db"));
        assert_eq!(db.results_dir(), dir.path().join("results"));
        assert_eq!(db.streams_dir(), dir.path().join("streams"));
    }

    #[tokio::test]
    async fn a_fresh_database_has_none_of_the_removed_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let names = db.read(|connection| Ok(tables(connection))).await.unwrap();
        for removed in [
            "job_metrics",
            "telemetry_outbox",
            "sessions",
            "target_sessions",
            "cards",
            "card_jobs",
            "card_moves",
        ] {
            assert!(!names.contains(removed), "{removed}");
        }
        assert!(names.contains("jobs") && names.contains("target_health"));
    }

    #[tokio::test]
    async fn reopening_a_database_keeps_its_rows_and_makes_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        db.write(|tx| {
            tx.execute(
                "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now')",
                [],
            )
        })
        .await
        .unwrap();
        db.close();
        let db = open(&dir);
        let root: String = db
            .read(|c| c.query_row("SELECT root FROM projects", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(root, "/p");
        assert!(backup_names(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn opening_retires_a_database_with_another_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        make_legacy(&dir.path().join("refract.db"), 14, true);
        let db = open(&dir);
        assert_eq!(scalar(&db, "PRAGMA user_version").await, SCHEMA_VERSION);
        assert_eq!(
            backup_names(dir.path()),
            [
                "refract.db.14.bak",
                "refract.db.14.bak-shm",
                "refract.db.14.bak-wal"
            ]
        );
    }

    #[test]
    fn opening_fails_when_the_directory_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(Database::open(&file.join("refract.db")).is_err());
    }

    #[tokio::test]
    async fn a_failed_write_rolls_back_every_change_of_its_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        db.write(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id, root, created_at) VALUES ('p', '/p', 'now');
                 INSERT INTO jobs(id, project_id, agent, profile, session, prompt, state, plan_json, created_at, updated_at)
                   VALUES ('j', 'p', 'advise', 'p', 'k', 'hello', 'queued', '{}', 'now', 'now');
                 INSERT INTO backend_sessions(project_id, session, agent, target_key, backend_session_id, updated_at)
                   VALUES ('p', 'k', 'advise', 't', 'old', 'now');
                 CREATE TRIGGER reject_job_update BEFORE UPDATE ON jobs
                   BEGIN SELECT RAISE(ABORT, 'job rejected'); END",
            )
        })
        .await
        .unwrap();
        let original = job_and_session(&db).await.unwrap();
        let error = db
            .write(|tx| {
                tx.execute(
                    "UPDATE backend_sessions SET backend_session_id = 'new' WHERE project_id = 'p'",
                    [],
                )?;
                tx.execute(
                    "UPDATE jobs SET state = 'succeeded', result = 'new result' WHERE id = 'j'",
                    [],
                )
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("job rejected"), "{error}");
        assert_eq!(job_and_session(&db).await.unwrap(), original);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn workers_write_concurrently_and_every_call_fails_after_close() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(open(&dir));
        let mut tasks = Vec::new();
        for index in 0..4 {
            let db = Arc::clone(&db);
            tasks.push(tokio::spawn(async move {
                db.write(move |tx| {
                    tx.execute(
                        "INSERT INTO projects(id, root, created_at) VALUES (?1, ?2, 'now')",
                        [index.to_string(), format!("/{index}")],
                    )
                })
                .await
                .unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM projects").await, 4);
        db.close();
        assert!(matches!(
            db.read(|c| c.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)))
                .await,
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            db.write(|_| Ok(())).await,
            Err(StoreError::Closed)
        ));
    }

    #[tokio::test]
    async fn blocking_work_runs_on_the_store_threads_not_on_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let caller = thread::current().id();
        let mut names = HashSet::new();
        for _ in 0..12 {
            let (name, id) = db
                .read(|_| {
                    let current = thread::current();
                    Ok((current.name().unwrap_or("").to_string(), current.id()))
                })
                .await
                .unwrap();
            assert_ne!(id, caller);
            assert!(name.starts_with("refract-db"));
            names.insert(name);
        }
        assert!(names.len() <= 4);
    }

    #[tokio::test]
    async fn a_cancelled_call_keeps_its_shield_and_close_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(open(&dir));
        let (started, started_rx) = std::sync::mpsc::channel::<()>();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        let caller = Arc::clone(&db);
        let task = tokio::spawn(async move {
            caller
                .read(move |_| {
                    started.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!finished.load(Ordering::SeqCst));
        release.send(()).unwrap();
        db.close();
        assert!(finished.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod facade_tests {
    use std::fs;

    use serde_json::json;

    use super::super::boards::{NewCheckpoint, NewPost};
    use super::super::jobs::{FinishJob, NewJob};
    use super::super::testing::{add_job, db_with_project, job, open, sql};
    use super::super::{boards, text_of};
    use super::*;

    const PLAN: &str =
        r#"{"selection": {"timeout_s": 120, "targets": ["a", "b"], "reasoning": "high"}}"#;

    fn done(text: &str, target: &str) -> FinishJob {
        FinishJob {
            result: text.to_owned(),
            target: target.to_owned(),
            ..FinishJob::default()
        }
    }

    fn failed_outcome() -> AttemptOutcome {
        AttemptOutcome {
            failure_kind: Some("transient".to_owned()),
            ..AttemptOutcome::default()
        }
    }

    async fn running(db: &Database, job_id: &str) {
        add_job(db, job_id).await;
        assert!(db.start_job(job_id).await.unwrap());
    }

    /// A job with one finished attempt.
    async fn started_job(dir: &tempfile::TempDir, job_id: &str) -> Database {
        let db = db_with_project(dir).await;
        running(&db, job_id).await;
        db
    }

    fn timestamps_to_placeholders(value: &mut Value) {
        match value {
            Value::Object(map) => map.values_mut().for_each(timestamps_to_placeholders),
            Value::Array(items) => items.iter_mut().for_each(timestamps_to_placeholders),
            Value::String(text)
                if text.len() == 32 && text.as_bytes()[10] == b'T' && text.ends_with("+00:00") =>
            {
                *text = "<ts>".to_owned();
            }
            _ => {}
        }
    }

    fn normalized(row: Row) -> Value {
        let mut value = Value::Object(row);
        timestamps_to_placeholders(&mut value);
        value
    }

    fn keys_of(row: &Row) -> Vec<&str> {
        row.keys().map(String::as_str).collect()
    }

    /// The pre-cursor reader.
    fn line_scan(path: &Path, committed: i64, after: i64, limit: i64) -> (Vec<Value>, i64, bool) {
        let text = fs::read_to_string(path).unwrap();
        let mut events = Vec::new();
        let mut last = after;
        for (index, line) in text.split_inclusive('\n').enumerate() {
            let seq = index as i64 + 1;
            if seq > committed {
                break;
            }
            if seq <= after {
                continue;
            }
            if events.len() as i64 >= limit {
                return (events, last, true);
            }
            let mut event = serde_json::from_str::<Value>(line).unwrap();
            event["seq"] = json!(seq);
            events.push(event);
            last = seq;
        }
        (events, last, false)
    }

    async fn stream_of(db: &Database, job_id: &str, count: usize) {
        let events = (1..=count)
            .map(|i| json!({"kind": "text", "data": {"text": format!("é{i}")}}))
            .collect();
        db.append_stream(job_id, events).await.unwrap();
    }

    #[tokio::test]
    async fn projects_read_back_in_root_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let view = db.upsert_project("b", "/b").await.unwrap();
        db.upsert_project("a", "/z").await.unwrap();
        assert_eq!((view.id.as_str(), view.root.as_str()), ("b", "/b"));
        assert!(view.created_at.ends_with("+00:00"));
        assert_eq!(db.project("b").await.unwrap(), Some(view.clone()));
        assert_eq!(db.project("zz").await.unwrap(), None);
        let roots: Vec<String> = db
            .projects()
            .await
            .unwrap()
            .into_iter()
            .map(|project| project.root)
            .collect();
        assert_eq!(roots, ["/b", "/z"]);
        assert_eq!(db.upsert_project("b", "/b2").await.unwrap().root, "/b2");
    }

    #[tokio::test]
    async fn begin_attempt_stores_the_new_session_flag() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "a").await;
        let first = db
            .begin_attempt("a", "t1", "initial", "", Some(true), "")
            .await
            .unwrap()
            .unwrap();
        db.finish_attempt(
            first,
            "failed",
            AttemptOutcome {
                replay_safe: true,
                ..failed_outcome()
            },
        )
        .await
        .unwrap();
        db.begin_attempt("a", "t1", "resume", "", Some(false), "")
            .await
            .unwrap();
        let flags: Vec<Value> = db
            .job_attempts("a")
            .await
            .unwrap()
            .iter()
            .map(|row| row["new_session"].clone())
            .collect();
        assert_eq!(flags, [json!(1), json!(0)]);
    }

    #[tokio::test]
    async fn begin_attempt_returns_none_unless_the_job_runs() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "queued").await;
        assert_eq!(
            db.begin_attempt("queued", "t1", "initial", "", None, "")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            db.begin_attempt("missing", "t1", "initial", "", None, "")
                .await
                .unwrap(),
            None
        );
        db.record_job_target("queued", "t1").await.unwrap();
        assert!(db.job_attempts("queued").await.unwrap().is_empty());
        db.start_job("queued").await.unwrap();
        db.record_job_target("queued", "t1").await.unwrap();
        db.record_job_target("queued", "t1").await.unwrap();
        db.record_job_target("queued", "t2").await.unwrap();
        let rows = db.job_attempts("queued").await.unwrap();
        let view: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| (text_of(row, "target"), text_of(row, "reason")))
            .collect();
        assert_eq!(view, [("t1", "initial"), ("t2", "fallback")]);
        db.finish_job("queued", "failed", FinishJob::default())
            .await
            .unwrap();
        assert_eq!(
            db.begin_attempt("queued", "t3", "retry", "", None, "")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn finishing_an_attempt_expires_its_open_questions_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for job_id in ["a", "b"] {
            running(&db, job_id).await;
        }
        let first = db
            .begin_attempt("a", "t1", "initial", "", None, "")
            .await
            .unwrap()
            .unwrap();
        db.begin_attempt("b", "t1", "initial", "", None, "")
            .await
            .unwrap();
        let expiring = db.ask_question("a", "which file?").await.unwrap().unwrap();
        let other = db.ask_question("b", "which dir?").await.unwrap().unwrap();
        assert!(db.attempt_asked_question(first).await.unwrap());

        db.finish_attempt(first, "failed", failed_outcome())
            .await
            .unwrap();

        assert_eq!(
            text_of(&db.question(expiring).await.unwrap().unwrap(), "state"),
            "expired"
        );
        assert_eq!(
            text_of(&db.question(other).await.unwrap().unwrap(), "state"),
            "open"
        );
    }

    #[tokio::test]
    async fn finishing_an_attempt_keeps_its_answered_questions() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "a").await;
        let attempt = db
            .begin_attempt("a", "t1", "initial", "", None, "")
            .await
            .unwrap()
            .unwrap();
        let question = db.ask_question("a", "proceed?").await.unwrap().unwrap();
        assert!(
            db.answer_question(question, "yes", "coordinator")
                .await
                .unwrap()
        );
        db.finish_attempt(attempt, "failed", failed_outcome())
            .await
            .unwrap();
        assert_eq!(
            text_of(&db.question(question).await.unwrap().unwrap(), "state"),
            "answered"
        );
    }

    #[tokio::test]
    async fn one_question_is_open_at_a_time_and_only_a_running_job_asks() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "q").await;
        let error = db.ask_question("q", "early?").await.unwrap_err();
        assert!(
            matches!(error, StoreError::JobNotRunning(ref id) if id == "q"),
            "{error:?}"
        );
        assert!(matches!(
            db.ask_question("missing", "x").await,
            Err(StoreError::JobNotRunning(_))
        ));
        db.start_job("q").await.unwrap();
        let first = db.ask_question("q", "one?").await.unwrap().unwrap();
        assert_eq!(db.ask_question("q", "two?").await.unwrap(), None);
        assert_eq!(
            int_of(&db.open_question("q").await.unwrap().unwrap(), "id"),
            Some(first)
        );
        assert!(db.expire_question(first).await.unwrap());
        assert!(!db.expire_question(first).await.unwrap());
        assert!(db.open_question("q").await.unwrap().is_none());
        assert!(db.ask_question("q", "three?").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_pruned_job_never_returns_a_leftover_result_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.finish_job("j", "succeeded", done("secret", "t"))
            .await
            .unwrap();
        let pruned = db
            .prune_retention("9999-01-01", "0000-01-01")
            .await
            .unwrap();
        assert_eq!(
            (pruned.content, pruned.rows),
            (vec!["j".to_owned()], Vec::new())
        );
        fs::create_dir_all(db.results_dir()).unwrap();
        fs::write(db.result_path("j"), "leftover").unwrap();
        assert_eq!(db.job("j").await.unwrap().unwrap().result.text, "");
        assert_eq!(
            db.job_detail("j").await.unwrap().unwrap()["result"]["text"],
            json!("")
        );
    }

    #[tokio::test]
    async fn finish_stores_flat_tokens_and_leaves_unknown_counters_null() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        for job_id in ["known", "unknown"] {
            running(&db, job_id).await;
        }
        let tokens = Tokens {
            input: Some(5),
            output: Some(7),
            cache_read: Some(0),
            ..Tokens::default()
        };
        let known = FinishJob {
            model: "m".to_owned(),
            duration_ms: Some(12),
            tokens,
            ..done("done", "primary")
        };
        db.finish_job("known", "succeeded", known).await.unwrap();
        let unknown = FinishJob {
            failure_kind: Some("transient".to_owned()),
            error: "boom".to_owned(),
            target: "primary".to_owned(),
            ..FinishJob::default()
        };
        db.finish_job("unknown", "failed", unknown).await.unwrap();

        let (known, unknown) = (
            db.job_record("known").await.unwrap().unwrap(),
            db.job_record("unknown").await.unwrap().unwrap(),
        );
        let columns = [
            "tok_context_used",
            "tok_context_window",
            "tok_input",
            "tok_output",
            "tok_cache_read",
            "tok_cache_write",
        ];
        let values: Vec<Value> = columns
            .iter()
            .map(|column| known[*column].clone())
            .collect();
        assert_eq!(
            values,
            [
                json!(null),
                json!(null),
                json!(5),
                json!(7),
                json!(0),
                json!(null)
            ]
        );
        assert!(columns.iter().all(|column| unknown[*column].is_null()));
        assert_eq!(
            (
                &known["model"],
                &known["duration_ms"],
                &known["failure_kind"]
            ),
            (&json!("m"), &json!(12), &Value::Null)
        );
        assert_eq!(
            (&unknown["failure_kind"], &unknown["error"]),
            (&json!("transient"), &json!("boom"))
        );
    }

    #[tokio::test]
    async fn job_view_reads_the_result_text_from_the_result_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.finish_job("j", "succeeded", done("full answer", "primary"))
            .await
            .unwrap();
        // The finish wrote the result file. A row without a stored result reads it.
        assert_eq!(
            fs::read_to_string(db.result_path("j")).unwrap(),
            "full answer"
        );
        let mut row = db.job_record("j").await.unwrap().unwrap();
        row.insert("result".to_owned(), Value::Null);
        let view = db.job_view(&row).unwrap();
        assert_eq!(view.result.text, "full answer");
        let all_none: IndexMap<String, Option<i64>> = [
            "context_used",
            "context_window",
            "input",
            "output",
            "cache_read",
            "cache_write",
        ]
        .iter()
        .map(|key| ((*key).to_owned(), None))
        .collect();
        assert_eq!(view.result.tokens, Some(all_none));
        // No file and no stored result: empty text.
        fs::remove_file(db.result_path("j")).unwrap();
        assert_eq!(db.job_view(&row).unwrap().result.text, "");
    }

    #[tokio::test]
    async fn job_view_matches_the_python_model() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        db.create_job(NewJob {
            plan_json: PLAN.to_owned(),
            ..job("j1")
        })
        .await
        .unwrap();
        db.start_job("j1").await.unwrap();
        let tokens = Tokens {
            input: Some(5),
            output: Some(7),
            ..Tokens::default()
        };
        let args = FinishJob {
            model: "m".to_owned(),
            duration_ms: Some(40),
            tokens,
            ..done("answer", "t1")
        };
        db.finish_job("j1", "succeeded", args).await.unwrap();
        add_job(&db, "j2").await;
        let to_value = |view: JobView| {
            let mut value = serde_json::to_value(view).unwrap();
            timestamps_to_placeholders(&mut value);
            value
        };
        let expected_tokens = json!({"context_used": null, "context_window": null, "input": 5, "output": 7, "cache_read": null, "cache_write": null});
        assert_eq!(
            to_value(db.job("j1").await.unwrap().unwrap()),
            json!({
                "id": "j1", "project_id": "p", "agent": "advise", "profile": "prof", "state": "succeeded", "session": "s",
                "target_id": "t1", "from_job": "", "created_at": "<ts>", "updated_at": "<ts>",
                "result": {"text": "answer", "error": "", "failure_kind": null, "model": "m", "duration_ms": 40,
                           "tokens": expected_tokens, "next_target": null},
                "reasoning": "high", "board_id": null, "phase": null
            })
        );
        let queued = to_value(db.job("j2").await.unwrap().unwrap());
        assert_eq!(
            queued["result"]["tokens"],
            json!({"context_used": null, "context_window": null, "input": null, "output": null, "cache_read": null, "cache_write": null})
        );
        assert_eq!(queued["result"]["model"], Value::Null);
        assert_eq!(
            (
                queued["state"].as_str(),
                queued["reasoning"].as_str(),
                queued["target_id"].as_str()
            ),
            (Some("queued"), Some(""), Some(""))
        );
        assert_eq!(db.job("missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn job_view_reads_the_next_target_and_the_board_binding() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db
            .create_board("p", "plan", super::super::testing::plan_phases())
            .await
            .unwrap();
        db.create_job(NewJob {
            board_id: Some(board.id.clone()),
            phase: Some(2),
            ..job("j")
        })
        .await
        .unwrap();
        db.start_job("j").await.unwrap();
        let args = FinishJob {
            error: "nope".to_owned(),
            next_target: "t2".to_owned(),
            failure_kind: Some("transient".to_owned()),
            ..FinishJob::default()
        };
        db.finish_job("j", "failed", args).await.unwrap();
        let view = db.job("j").await.unwrap().unwrap();
        assert_eq!(
            (view.board_id.as_deref(), view.phase),
            (Some(board.id.as_str()), Some(2))
        );
        assert_eq!(view.result.next_target.as_deref(), Some("t2"));
        assert_eq!(
            (
                view.result.error.as_str(),
                view.result.failure_kind.as_deref()
            ),
            ("nope", Some("transient"))
        );
        assert_eq!(view.state, JobState::Failed);
    }

    #[tokio::test]
    async fn job_detail_matches_the_python_shape() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        db.create_job(NewJob {
            plan_json: PLAN.to_owned(),
            ..job("j1")
        })
        .await
        .unwrap();
        db.start_job("j1").await.unwrap();
        let attempt = db
            .begin_attempt("j1", "t1", "initial", "", Some(true), "")
            .await
            .unwrap()
            .unwrap();
        db.record_attempt_session(attempt, "bs-1").await.unwrap();
        assert!(
            db.update_attempt_steps(attempt, json!([{"title": "x", "status": "done"}]))
                .await
                .unwrap()
        );
        let tokens = Tokens {
            input: Some(5),
            output: Some(7),
            ..Tokens::default()
        };
        let args = FinishJob {
            model: "m".to_owned(),
            duration_ms: Some(40),
            tokens,
            ..done("answer", "t1")
        };
        db.finish_job("j1", "succeeded", args).await.unwrap();

        let detail = db.job_detail("j1").await.unwrap().unwrap();
        assert_eq!(
            keys_of(&detail),
            [
                "id",
                "state",
                "project_id",
                "project_root",
                "agent",
                "profile",
                "target",
                "session",
                "failure_kind",
                "created_at",
                "updated_at",
                "started_at",
                "finished_at",
                "prompt",
                "from_job",
                "result",
                "dismissed",
                "title",
                "host",
                "steps",
                "timeout_s",
                "target_count",
                "reasoning",
                "effective_reasoning",
                "attempts",
                "backend_session_id"
            ]
        );
        assert_eq!(
            keys_of(detail["result"].as_object().unwrap()),
            [
                "text",
                "error",
                "failure_kind",
                "model",
                "duration_ms",
                "tokens"
            ]
        );
        let tokens = json!({"context_used": null, "context_window": null, "input": 5, "output": 7, "cache_read": null, "cache_write": null});
        assert_eq!(
            normalized(detail),
            json!({
                "id": "j1", "state": "succeeded", "project_id": "p", "project_root": "/p", "agent": "advise",
                "profile": "prof", "target": "t1", "session": "s", "failure_kind": null,
                "created_at": "<ts>", "updated_at": "<ts>", "started_at": "<ts>", "finished_at": "<ts>",
                "prompt": "hello", "from_job": "",
                "result": {"text": "answer", "error": "", "failure_kind": null, "model": "m", "duration_ms": 40, "tokens": tokens},
                "dismissed": false, "title": "hello", "host": false,
                "steps": [{"title": "x", "status": "done"}],
                "timeout_s": 120, "target_count": 2, "reasoning": "high", "effective_reasoning": "",
                "attempts": [{
                    "seq": 1, "reason": "initial", "target": "t1", "backend": "", "model": "m", "reasoning": "",
                    "state": "succeeded", "failure_kind": null, "started_at": "<ts>", "finished_at": "<ts>",
                    "duration_ms": 40, "replay_safe": false, "tokens": tokens, "backend_session_id": "bs-1"
                }],
                "backend_session_id": "bs-1"
            })
        );
        assert_eq!(
            db.job_steps("j1").await.unwrap(),
            Some(json!([{"title": "x", "status": "done"}]))
        );
        assert!(db.job_detail("missing").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn job_detail_reads_only_integer_timeouts_and_list_targets_of_a_plan() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let plans = [
            ("bool", r#"{"selection": {"timeout_s": true}}"#),
            ("float", r#"{"selection": {"timeout_s": 5.0}}"#),
            (
                "text",
                r#"{"selection": {"timeout_s": "9", "targets": "x", "reasoning": 3}}"#,
            ),
            ("broken", "not json"),
            ("list", "[1, 2]"),
            ("negative", r#"{"selection": {"timeout_s": -3}}"#),
        ];
        for (id, plan) in plans {
            db.create_job(NewJob {
                plan_json: plan.to_owned(),
                ..job(id)
            })
            .await
            .unwrap();
            let detail = db.job_detail(id).await.unwrap().unwrap();
            let view: Vec<&Value> = ["steps", "target_count", "reasoning", "backend_session_id"]
                .iter()
                .map(|key| &detail[*key])
                .collect();
            assert_eq!(
                view,
                [&Value::Null, &Value::Null, &json!(""), &Value::Null],
                "{id}"
            );
            assert_eq!(detail["attempts"], json!([]), "{id}");
            // Python keeps a negative integer, and drops a bool and a float.
            let expected = if id == "negative" {
                json!(-3)
            } else {
                Value::Null
            };
            assert_eq!(detail["timeout_s"], expected, "{id}");
        }
    }

    #[tokio::test]
    async fn active_overview_jobs_read_a_positive_integer_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let plans = [
            ("j2", r#"{"selection": {"timeout_s": true}}"#),
            ("j3", r#"{"selection": {"timeout_s": 5.0}}"#),
            ("j4", r#"{"selection": {"timeout_s": "9"}}"#),
            ("j5", "not json"),
            ("j6", r#"{"selection": {"timeout_s": 30}}"#),
            ("j7", r#"{"selection": {"timeout_s": 7}}"#),
            ("j8", r#"{"selection": {"timeout_s": -3}}"#),
            ("j9", "[1, 2]"),
        ];
        for (id, plan) in plans {
            db.create_job(NewJob {
                plan_json: plan.to_owned(),
                ..job(id)
            })
            .await
            .unwrap();
        }
        db.start_job("j6").await.unwrap();
        let rows = db.active_overview_jobs().await.unwrap();
        let view: Vec<(&str, &Value)> = rows
            .iter()
            .map(|row| (text_of(row, "id"), &row["timeout_s"]))
            .collect();
        let zero = json!(0);
        let (thirty, seven) = (json!(30), json!(7));
        assert_eq!(
            view,
            [
                ("j2", &zero),
                ("j3", &zero),
                ("j4", &zero),
                ("j5", &zero),
                ("j6", &thirty),
                ("j7", &seven),
                ("j8", &zero),
                ("j9", &zero)
            ]
        );
        assert_eq!(
            keys_of(&rows[0]),
            [
                "id",
                "state",
                "agent",
                "profile",
                "project_root",
                "created_at",
                "started_at",
                "target",
                "effective_reasoning",
                "attempt_seq",
                "attempt_started_at",
                "steps",
                "title",
                "timeout_s"
            ]
        );
    }

    #[tokio::test]
    async fn live_jobs_hold_parsed_steps() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j6").await;
        db.start_job("j6").await.unwrap();
        add_job(&db, "idle").await;
        let rows = db.live_jobs(50).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["steps"], Value::Null);
        assert_eq!(
            keys_of(&rows[0]),
            [
                "id",
                "state",
                "agent",
                "profile",
                "target",
                "model",
                "project_root",
                "started_at",
                "updated_at",
                "steps",
                "events_committed"
            ]
        );
        let attempt = db
            .begin_attempt("j6", "t1", "initial", "", None, "")
            .await
            .unwrap()
            .unwrap();
        db.update_attempt_steps(attempt, json!([{"title": "a", "status": "doing"}]))
            .await
            .unwrap();
        let rows = db.live_jobs(50).await.unwrap();
        assert_eq!(rows[0]["steps"], json!([{"title": "a", "status": "doing"}]));
        assert!(db.live_jobs(0).await.unwrap().is_empty());
        // Equal steps change nothing, and a finished attempt cannot take steps.
        assert!(
            !db.update_attempt_steps(attempt, json!([{"title": "a", "status": "doing"}]))
                .await
                .unwrap()
        );
        db.finish_attempt(attempt, "failed", failed_outcome())
            .await
            .unwrap();
        let error = db
            .update_attempt_steps(attempt, json!([]))
            .await
            .unwrap_err();
        assert!(
            matches!(error, StoreError::AttemptNotRunning(_)),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn the_replay_safe_mark_lands_on_the_open_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.begin_attempt("j", "t1", "initial", "", None, "")
            .await
            .unwrap();
        assert_eq!(
            db.job_attempts("j").await.unwrap()[0]["replay_safe"],
            json!(0)
        );
        db.mark_attempt_replay_safe("j", true).await.unwrap();
        assert_eq!(
            db.job_attempts("j").await.unwrap()[0]["replay_safe"],
            json!(1)
        );
    }

    #[tokio::test]
    async fn open_host_job_writes_the_job_and_attempt_one_and_finish_host_job_writes_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let board = db
            .create_board("p", "wave", super::super::testing::plan_phases())
            .await
            .unwrap();
        let host = NewHostJob {
            job_id: "host".to_owned(),
            project_id: "p".to_owned(),
            agent: "worker".to_owned(),
            profile: "ignored".to_owned(),
            prompt: "x".to_owned(),
            plan_json: "{}".to_owned(),
            session: "s".to_owned(),
            board_id: board.id.clone(),
            phase: 1,
            role: String::new(),
        };
        let attempt = db.open_host_job(host.clone(), "sonnet").await.unwrap();
        let row = db.job_record("host").await.unwrap().unwrap();
        assert_eq!(
            (
                text_of(&row, "state"),
                text_of(&row, "owner"),
                text_of(&row, "profile")
            ),
            ("running", "host", "host")
        );
        let attempts = db.job_attempts("host").await.unwrap();
        assert_eq!(
            (
                int_of(&attempts[0], "id"),
                text_of(&attempts[0], "target"),
                text_of(&attempts[0], "model"),
                int_of(&attempts[0], "seq")
            ),
            (Some(attempt), "host", "sonnet", Some(1))
        );
        // A second open with the same ID fails and leaves no extra attempt.
        assert!(db.open_host_job(host, "sonnet").await.is_err());
        assert_eq!(db.job_attempts("host").await.unwrap().len(), 1);

        assert!(
            db.finish_host_job("host", "succeeded", "all done", "", "")
                .await
                .unwrap()
        );
        assert!(
            !db.finish_host_job("host", "failed", "late", "", "")
                .await
                .unwrap()
        );
        assert_eq!(
            fs::read_to_string(db.result_path("host")).unwrap(),
            "all done"
        );
        assert_eq!(
            text_of(&db.job_attempts("host").await.unwrap()[0], "state"),
            "succeeded"
        );
        let query = boards::PostQuery {
            kind: Some("result".to_owned()),
            ..boards::PostQuery::default()
        };
        let posts = db.posts(&board.id, query).await.unwrap();
        assert_eq!(
            (
                posts.len(),
                posts[0].body.as_str(),
                posts[0].author_job_id.as_deref()
            ),
            (1, "all done", Some("host"))
        );
        // A daemon job is not a host job.
        running(&db, "daemon").await;
        assert!(
            !db.finish_host_job("daemon", "succeeded", "x", "", "")
                .await
                .unwrap()
        );
        assert!(!db.result_path("daemon").exists());
    }

    #[tokio::test]
    async fn finish_job_writes_the_result_file_once_and_a_lost_finish_writes_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        assert!(
            db.finish_job("j", "succeeded", done("first", "t"))
                .await
                .unwrap()
        );
        assert!(
            !db.finish_job("j", "failed", done("second", "t"))
                .await
                .unwrap()
        );
        assert_eq!(fs::read_to_string(db.result_path("j")).unwrap(), "first");
        assert!(
            !db.finish_job("missing", "failed", done("x", "t"))
                .await
                .unwrap()
        );
        assert!(!db.result_path("missing").exists());
    }

    #[tokio::test]
    async fn finish_fresh_job_success_replaces_the_backend_sessions_of_the_route() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.store_session("p", "s", "advise", "old", "b-old")
            .await
            .unwrap();
        let success = FreshSuccess {
            job_id: "j".to_owned(),
            project_id: "p".to_owned(),
            session: "s".to_owned(),
            agent: "advise".to_owned(),
            target: "t1".to_owned(),
            target_key: "k1".to_owned(),
            backend_session_id: "b-new".to_owned(),
            text: "fresh".to_owned(),
            model: "m".to_owned(),
            ..FreshSuccess::default()
        };
        assert!(db.finish_fresh_job_success(success.clone()).await.unwrap());
        assert_eq!(db.session("p", "s", "advise", "old").await.unwrap(), "");
        assert_eq!(db.session("p", "s", "advise", "k1").await.unwrap(), "b-new");
        assert_eq!(db.sticky_target("p", "s", "advise").await.unwrap(), "t1");
        assert_eq!(fs::read_to_string(db.result_path("j")).unwrap(), "fresh");
        // A second call finds the job terminal: it changes no session and writes no file.
        let again = FreshSuccess {
            backend_session_id: "b-late".to_owned(),
            text: "late".to_owned(),
            ..success
        };
        assert!(!db.finish_fresh_job_success(again).await.unwrap());
        assert_eq!(db.session("p", "s", "advise", "k1").await.unwrap(), "b-new");
        assert_eq!(fs::read_to_string(db.result_path("j")).unwrap(), "fresh");
    }

    #[tokio::test]
    async fn a_fresh_success_writes_a_complete_attempt_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j").await;
        sql(
            &db,
            r#"UPDATE jobs SET plan_json='{"targets":[{"id":"target","backend":"claude"}]}', fresh=1"#,
        )
        .await;
        let success = FreshSuccess {
            job_id: "j".to_owned(),
            project_id: "p".to_owned(),
            session: "s".to_owned(),
            agent: "advise".to_owned(),
            target: "target".to_owned(),
            target_key: "target-key".to_owned(),
            backend_session_id: "backend-session".to_owned(),
            text: "done".to_owned(),
            model: "model-x".to_owned(),
            tokens: Tokens {
                input: Some(11),
                output: Some(3),
                ..Tokens::default()
            },
            ..FreshSuccess::default()
        };
        assert!(db.finish_fresh_job_success(success).await.unwrap());
        let row: String = db
            .read(|c| {
                c.query_row(
                    "SELECT state || '|' || target || '|' || backend || '|' || model || '|' || tok_input \
                     || '|' || tok_output FROM attempts WHERE job_id='j'",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(row, "succeeded|target|claude|model-x|11|3");
    }

    #[tokio::test]
    async fn stream_events_append_to_a_jsonl_file_beside_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.append_stream(
            "j",
            vec![
                json!({"kind": "text", "data": {"text": "a"}}),
                json!({"kind": "text", "data": {"text": "b"}}),
            ],
        )
        .await
        .unwrap();
        db.append_stream("j", vec![json!({"kind": "tool", "data": {"name": "c"}})])
            .await
            .unwrap();
        let path = db.stream_path("j");
        assert_eq!(path, dir.path().join("streams").join("j.jsonl"));
        let kinds: Vec<String> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(kinds, ["text", "text", "tool"]);
        let tail = db.tail_stream("j", 2, None).await.unwrap();
        let seqs: Vec<i64> = tail
            .iter()
            .map(|event| int_of(event, "seq").unwrap())
            .collect();
        assert_eq!(seqs, [2, 3]);
        assert_eq!(db.tail_stream("j", 5, Some(1)).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pruning_deletes_the_job_row_the_stream_and_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.append_stream("j", vec![json!({"kind": "text", "data": {"text": "a"}})])
            .await
            .unwrap();
        db.finish_job("j", "succeeded", done("answer", "primary"))
            .await
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(db.result_path("j"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let pruned = db
            .prune_retention("9999-01-01T00:00:00Z", "9999-01-01T00:00:00Z")
            .await
            .unwrap();
        assert_eq!(pruned.rows, ["j"]);
        assert!(db.job_record("j").await.unwrap().is_none());
        assert!(!db.stream_path("j").exists());
        assert!(!db.result_path("j").exists());
    }

    #[tokio::test]
    async fn a_reopened_database_keeps_its_jobs_and_makes_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        db.close();
        let reopened = open(&dir);
        assert!(reopened.job_record("j").await.unwrap().is_some());
        let backups: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".bak"))
            .collect();
        assert!(backups.is_empty(), "{backups:?}");
    }

    #[tokio::test]
    async fn read_stream_equals_the_line_scan_and_reports_whether_the_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        assert_eq!(
            db.read_stream("j", 0, 10).await.unwrap(),
            (Vec::new(), 0, false, false)
        );
        stream_of(&db, "j", 25).await;
        for after in [0, 1, 7, 24, 25, 26, 99] {
            for limit in [1, 5, 500] {
                let (events, last, more, exists) = db.read_stream("j", after, limit).await.unwrap();
                let events: Vec<Value> = events.into_iter().map(Value::Object).collect();
                assert_eq!(
                    (events, last, more),
                    line_scan(&db.stream_path("j"), 25, after, limit),
                    "after {after} limit {limit}"
                );
                assert!(exists);
            }
        }
        db.transcripts().remove("j").unwrap();
        assert_eq!(
            db.read_stream("j", 10, 5).await.unwrap(),
            (Vec::new(), 10, false, false)
        );
        assert!(db.transcripts().cursor_seqs("j").is_empty());
    }

    #[tokio::test]
    async fn read_stream_pages_chain_and_a_finished_job_keeps_no_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let db = started_job(&dir, "j").await;
        stream_of(&db, "j", 23).await;
        let mut seen = Vec::new();
        let (mut after, mut more) = (0, true);
        while more {
            let (events, last, has_more, _) = db.read_stream("j", after, 5).await.unwrap();
            seen.extend(events.iter().map(|event| int_of(event, "seq").unwrap()));
            (after, more) = (last, has_more);
        }
        assert_eq!(seen, (1..=23).collect::<Vec<i64>>());
        assert!(!db.transcripts().cursor_seqs("j").is_empty());

        db.finish_job("j", "succeeded", done("done", "primary"))
            .await
            .unwrap();
        assert!(db.transcripts().cursor_seqs("j").is_empty());
        let (events, last, more, _) = db.read_stream("j", 10, 5).await.unwrap();
        assert_eq!(
            (int_of(&events[0], "seq"), last, more),
            (Some(11), 15, true)
        );
        assert!(db.transcripts().cursor_seqs("j").is_empty());
    }

    #[tokio::test]
    async fn the_facade_lists_jobs_and_counts_them() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "a").await;
        add_job(&db, "b").await;
        add_job(&db, "c").await;
        db.start_job("b").await.unwrap();
        db.start_job("c").await.unwrap();
        db.finish_job("c", "succeeded", done("ok", "t"))
            .await
            .unwrap();
        db.set_pgid("b", 4242).await.unwrap();
        let record = db.job_record("b").await.unwrap().unwrap();
        assert_eq!(int_of(&record, "pgid"), Some(4242));

        assert_eq!(db.queued_jobs().await.unwrap().len(), 1);
        let counts = db.active_job_counts().await.unwrap();
        assert_eq!((counts.queued, counts.running), (1, 1));
        assert!(!db.checkout_job_active("other").await.unwrap());
        assert!(db.checkout_job_active("p").await.unwrap());
        let (active, recent, older) = db.job_overview("p", 10).await.unwrap();
        assert_eq!((active.len(), recent.len(), older), (2, 1, 0));
        let views = db.jobs("p").await.unwrap();
        assert_eq!(views.len(), 3);
        let snapshot = db
            .wait_snapshot(&["a".to_owned(), "missing".to_owned()])
            .await
            .unwrap();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(
            (
                snapshot[0].0.as_ref().map(|view| view.id.as_str()),
                snapshot[0].1
            ),
            (Some("a"), false)
        );
        assert_eq!((snapshot[1].0.clone(), snapshot[1].1), (None, false));
        db.ask_question("b", "q?").await.unwrap();
        assert!(db.wait_snapshot(&["b".to_owned()]).await.unwrap()[0].1);

        let (rows, cursor) = db
            .job_summaries(SummaryFilter {
                limit: 2,
                ..SummaryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!((rows.len(), cursor.is_some()), (2, true));
        assert!(
            db.job_filter_options()
                .await
                .unwrap()
                .contains_key("agents")
        );
        let (total, failures) = db.recent_failures("0000-01-01", 10).await.unwrap();
        assert_eq!((total, failures.len()), (0, 0));
        assert_eq!(
            db.set_job_dismissed("c", true).await.unwrap(),
            "invalid_state"
        );
        assert_eq!(
            db.set_job_dismissed("nope", true).await.unwrap(),
            "unknown_job"
        );

        let interrupted = db.interrupt_active_jobs().await.unwrap();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(
            text_of(&db.job_record("b").await.unwrap().unwrap(), "state"),
            "interrupted"
        );
        assert_eq!(db.set_job_dismissed("b", true).await.unwrap(), "updated");
    }

    #[tokio::test]
    async fn sticky_targets_and_backend_sessions_go_through_the_facade() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        assert_eq!(db.sticky_target("p", "s", "advise").await.unwrap(), "");
        db.store_session("p", "s", "advise", "k", "b1")
            .await
            .unwrap();
        db.store_session("p", "s", "advise", "k2", "b2")
            .await
            .unwrap();
        assert_eq!(db.session("p", "s", "advise", "k").await.unwrap(), "b1");
        assert_eq!(db.session("p", "s", "advise", "k2").await.unwrap(), "b2");
    }

    #[tokio::test]
    async fn target_health_opens_the_circuit_probes_it_and_closes_it_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir);
        let health = db.target_health("t").await.unwrap();
        assert_eq!(
            (
                health.consecutive_failures,
                health.circuit_open_until.as_str()
            ),
            (0, "")
        );
        for expected in [1, 2] {
            let count = db
                .record_target_failure("t", "", FailureOptions::default())
                .await
                .unwrap();
            assert_eq!(count, expected);
            assert_eq!(db.target_health("t").await.unwrap().circuit_open_until, "");
        }
        assert_eq!(
            db.record_target_failure("t", "", FailureOptions::default())
                .await
                .unwrap(),
            3
        );
        let opened = db.target_health("t").await.unwrap();
        assert!(!opened.circuit_open_until.is_empty());
        assert_eq!(opened.cooldown_s, 60);
        // A probe needs a circuit that has reached its time.
        assert!(
            !db.claim_target_probe("t", "probe-1", "0000-01-01")
                .await
                .unwrap()
        );
        assert!(
            db.claim_target_probe("t", "probe-1", "9999-01-01")
                .await
                .unwrap()
        );
        assert!(
            !db.claim_target_probe("t", "probe-2", "9999-01-01")
                .await
                .unwrap()
        );
        db.release_target_probe("t", "probe-2").await.unwrap();
        assert_eq!(db.target_health("t").await.unwrap().probe_job_id, "probe-1");
        db.release_target_probe("t", "probe-1").await.unwrap();
        assert_eq!(db.target_health("t").await.unwrap().probe_job_id, "");
        // A failed probe doubles the cooldown.
        let options = FailureOptions {
            failed_probe: true,
            ..FailureOptions::default()
        };
        db.record_target_failure("t", "", options).await.unwrap();
        assert_eq!(db.target_health("t").await.unwrap().cooldown_s, 120);
        db.record_target_success("t", 60, None).await.unwrap();
        let healed = db.target_health("t").await.unwrap();
        assert_eq!(
            (
                healed.consecutive_failures,
                healed.circuit_open_until.as_str(),
                healed.cooldown_s
            ),
            (0, "", 60)
        );
        assert!(!healed.last_success_at.is_empty());
        db.claim_target_probe("t", "x", "9999-01-01").await.unwrap();
        assert_eq!(db.reset_orphaned_target_probes(None).await.unwrap(), 0);
    }

    /// The data of the Python cross-check. It writes a database only when REFRACT_RS_CROSSCHECK is set, prints the
    /// path, and a Python script outside the repository reads the rows back through `refract.store`.
    #[tokio::test]
    async fn crosscheck_database_for_the_python_read_back() {
        if std::env::var_os("REFRACT_RS_CROSSCHECK").is_none() {
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("refract-rs-crosscheck-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("refract.db");
        let db = Database::open(&path).unwrap();
        db.upsert_project("p", "/p").await.unwrap();

        // Jobs, attempts, questions, a stream, and the result file.
        let board = db
            .create_board("p", "wave", super::super::testing::plan_phases())
            .await
            .unwrap();
        let bound = NewJob {
            plan_json: PLAN.to_owned(),
            board_id: Some(board.id.clone()),
            phase: Some(1),
            ..job("j1")
        };
        db.create_job(bound).await.unwrap();
        assert!(db.start_job("j1").await.unwrap());
        let first = db
            .begin_attempt("j1", "t1", "initial", "high", Some(true), "bs-1")
            .await
            .unwrap()
            .unwrap();
        db.update_attempt_steps(first, json!([{"title": "a", "status": "doing"}]))
            .await
            .unwrap();
        let question = db.ask_question("j1", "which one?").await.unwrap().unwrap();
        assert!(
            db.answer_question(question, "this one", "user")
                .await
                .unwrap()
        );
        let tokens = Tokens {
            context_used: Some(7),
            context_window: Some(200_000),
            input: Some(10),
            output: Some(5),
            ..Tokens::default()
        };
        let outcome = AttemptOutcome {
            failure_kind: Some("transient".to_owned()),
            replay_safe: true,
            model: "m1".to_owned(),
            duration_ms: Some(12),
            tokens,
        };
        db.finish_attempt(first, "failed", outcome).await.unwrap();
        db.begin_attempt("j1", "t2", "retry", "", Some(false), "")
            .await
            .unwrap()
            .unwrap();
        let finish = FinishJob {
            result: "all done \u{e9}".to_owned(),
            target: "t2".to_owned(),
            model: "m2".to_owned(),
            duration_ms: Some(1500),
            tokens,
            attempts: Some(2),
            replay_safe: Some(true),
            ..FinishJob::default()
        };
        assert!(db.finish_job("j1", "succeeded", finish).await.unwrap());
        db.append_stream(
            "j1",
            vec![
                json!({"type": "text", "n": 1.5}),
                json!({"type": "end", "ok": true}),
            ],
        )
        .await
        .unwrap();
        db.create_job(NewJob {
            session: "s2".to_owned(),
            ..job("j2")
        })
        .await
        .unwrap();
        db.create_job(job("j3")).await.unwrap();
        assert!(db.start_job("j3").await.unwrap());
        let failing = FinishJob {
            error: "boom".to_owned(),
            failure_kind: Some("request_fatal".to_owned()),
            ..FinishJob::default()
        };
        assert!(db.finish_job("j3", "failed", failing).await.unwrap());
        let host = NewHostJob {
            job_id: "host".to_owned(),
            project_id: "p".to_owned(),
            agent: "worker".to_owned(),
            profile: "ignored".to_owned(),
            prompt: "x".to_owned(),
            plan_json: "{}".to_owned(),
            session: "hs".to_owned(),
            board_id: board.id.clone(),
            phase: 2,
            role: String::new(),
        };
        db.open_host_job(host, "sonnet").await.unwrap();
        assert!(
            db.finish_host_job("host", "succeeded", "host text", "", "")
                .await
                .unwrap()
        );

        // Sessions and target health.
        db.store_session("p", "s", "advise", "t2", "bs-2")
            .await
            .unwrap();
        sessions::set_sticky_target(&db, "p", "s", "advise", "t2")
            .await
            .unwrap();
        db.record_target_failure("t9", "", FailureOptions::default())
            .await
            .unwrap();

        // The board: state, a phase, claims, debt, posts, and a checkpoint.
        let board = db
            .write_board_state(
                &board.id,
                board.revision,
                Some("BLOCKED"),
                Some(json!({"b": 1, "a": [1, 2.5], "\u{e9}": "\u{fc}"})),
            )
            .await
            .unwrap();
        let set = json!({"status": "implementing", "impl_job": "j1", "summary": "Store landed"});
        let board = db
            .update_phase(
                &board.id,
                board.revision,
                1,
                set.as_object().unwrap().clone(),
            )
            .await
            .unwrap();
        let claims = vec![
            (1, vec!["src/store.py".to_owned()]),
            (2, vec!["src/tools".to_owned()]),
        ];
        let board = db
            .set_claims(&board.id, board.revision, claims, false)
            .await
            .unwrap();
        let board = db
            .add_debt(&board.id, board.revision, 2, "Second phase", "user")
            .await
            .unwrap();
        for (phase, kind, mentions) in [
            (Some(1), "decision", vec![]),
            (Some(2), "note", vec!["role:worker", "phase:1"]),
            (None, "note", vec!["all"]),
        ] {
            let post = NewPost {
                phase,
                author_kind: "job".to_owned(),
                author_job_id: Some("j1".to_owned()),
                kind: kind.to_owned(),
                body: format!("{kind} body \u{e9}"),
                mentions: mentions.into_iter().map(str::to_owned).collect(),
            };
            db.add_post(&board.id, post).await.unwrap();
        }
        db.mark_read(&board.id, "job:j1", 2).await.unwrap();
        let checkpoint = NewCheckpoint {
            phase: Some(1),
            label: "base".to_owned(),
            manifest_sha: "abc123".to_owned(),
            files: 3,
            bytes: 10,
        };
        let checkpoint = db.add_checkpoint(&board.id, checkpoint).await.unwrap();
        db.close();
        println!("REFRACT_RS_CROSSCHECK_DB={}", path.display());
        println!(
            "REFRACT_RS_CROSSCHECK_BOARD={} CHECKPOINT={}",
            board.id, checkpoint.id
        );
    }
}
