//! Port of `server/src/refract/runner/jobs.py`: `JobRunner` runs one queued job through the `TargetExecutor` and
//! commits its terminal state.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use refract_agent_cli::transport::{BoxFuture, CancelToken};
use serde_json::Value;

use crate::config::Config;
use crate::models::{ApiError, ProjectView};
use crate::runner::attempts::{
    ExecError, ExecuteParams, TargetExecutionResult, TargetExecutor, tokens_of,
};
use crate::runner::drivers::{DriverOutcome, DriverResult};
use crate::runner::notify::JobNotifier;
use crate::runner::outcomes::{AttemptOutcome, attempt_outcome};
use crate::runner::planning::parse_execution_plan;
use crate::runner::session_scope::job_session_key;
use crate::store::boards::NewPost;
use crate::store::database::FreshSuccess;
use crate::store::jobs::FinishJob;
use crate::store::{Database, Row, StoreError};

/// Builds the workspace of a phase job on a `workspaces` board. It ports `WorkspaceManager.prepare`.
pub trait WorkspaceProvider: Send + Sync {
    fn prepare<'a>(
        &'a self,
        board_id: &'a str,
        phase: i64,
    ) -> BoxFuture<'a, Result<PathBuf, ApiError>>;
}

/// Writes the final handoff of a succeeded worker job. It ports `checkpoint_policy` and `handoff` of
/// `board_handoffs`.
pub trait HandoffWriter: Send + Sync {
    fn final_handoff<'a>(
        &'a self,
        board_id: &'a str,
        phase: i64,
        job_id: &'a str,
        project_root: &'a Path,
        config: &'a Config,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Called with the job ID, the terminal state, and whether this call committed the transition.
pub type TerminalCallback =
    Arc<dyn Fn(String, String, bool) -> BoxFuture<'static, ()> + Send + Sync>;
/// Called with the job ID when the job runs.
pub type StartedCallback = Arc<dyn Fn(&str) + Send + Sync>;

struct NoopNotifier;

impl JobNotifier for NoopNotifier {
    fn notify<'a>(&'a self, _job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// How `run_job` ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    /// The job was not queued, the daemon is stopping, or the job waits behind its session. It keeps its row.
    Skipped,
    /// The job reached a terminal state. `changed` is true when this run committed the transition.
    Finished { state: String, changed: bool },
    /// A step failed after the job started and the terminal commit did not complete.
    Failed,
}

/// The state that the run changes while it goes on.
struct RunState {
    final_state: String,
    committed_state: Option<String>,
    outcome: Option<AttemptOutcome>,
    changed: bool,
}

/// Runs one queued job through the `TargetExecutor` and commits its terminal state.
pub struct JobRunner {
    pub database: Arc<Database>,
    pub targets: Arc<TargetExecutor>,
    pub is_closing: Arc<AtomicBool>,
    pub notifier: Arc<dyn JobNotifier>,
    pub on_terminal: Option<TerminalCallback>,
    pub on_started: Option<StartedCallback>,
    pub workspaces: Option<Arc<dyn WorkspaceProvider>>,
    pub handoffs: Option<Arc<dyn HandoffWriter>>,
}

fn finish_with(outcome: &AttemptOutcome) -> FinishJob {
    FinishJob {
        failure_kind: outcome.failure_kind.map(str::to_owned),
        model: outcome.model.clone(),
        duration_ms: outcome.duration_ms,
        tokens: tokens_of(outcome),
        replay_safe: outcome.replay_safe,
        ..FinishJob::default()
    }
}

fn text_of(row: &Row, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

impl JobRunner {
    pub fn new(
        database: Arc<Database>,
        targets: Arc<TargetExecutor>,
        is_closing: Arc<AtomicBool>,
    ) -> Self {
        Self {
            database,
            targets,
            is_closing,
            notifier: Arc::new(NoopNotifier),
            on_terminal: None,
            on_started: None,
            workspaces: None,
            handoffs: None,
        }
    }

    fn closing(&self) -> bool {
        self.is_closing.load(Ordering::SeqCst)
    }

    async fn notify(&self, job_id: &str) {
        if let Err(error) = self.notifier.notify(job_id).await {
            tracing::warn!(
                event = "job.resource_notification_failed",
                job_id,
                error = error.as_str(),
                "Job resource notification failed"
            );
        }
    }

    /// Commit a terminal state and report it.
    async fn finish_reporting(
        &self,
        job_id: &str,
        state: &str,
        notify: bool,
        finish: FinishJob,
    ) -> Result<bool, StoreError> {
        let changed = self.database.finish_job(job_id, state, finish).await?;
        self.terminal(job_id, state, changed).await;
        if notify {
            self.notify(job_id).await;
        }
        Ok(changed)
    }

    /// Report that the job runs. A failing callback must not fail the started job.
    fn started(&self, job_id: &str) {
        if let Some(callback) = &self.on_started {
            let callback = callback.clone();
            let id = job_id.to_owned();
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(&id))).is_err() {
                tracing::error!(
                    event = "job.started_callback_failed",
                    job_id,
                    "Job started callback failed"
                );
            }
        }
    }

    /// Report a terminal state. `changed` is true only for the call that committed the transition.
    async fn terminal(&self, job_id: &str, state: &str, changed: bool) {
        if let Some(callback) = &self.on_terminal {
            callback(job_id.to_owned(), state.to_owned(), changed).await;
        }
    }

    fn failure_state(&self, cancel: &CancelToken) -> &'static str {
        if cancel.is_cancelled() && self.closing() {
            "interrupted"
        } else if cancel.is_cancelled() {
            "cancelled"
        } else {
            "failed"
        }
    }

    /// Run one queued job to its terminal state.
    pub async fn run(&self, job_id: &str, cancel: &CancelToken) -> JobOutcome {
        let started_at = Instant::now();
        let record = match self.database.job_record(job_id).await {
            Ok(Some(record)) if text_of(&record, "state") == "queued" => record,
            _ => return JobOutcome::Skipped,
        };
        let project_id = text_of(&record, "project_id");
        let project = match self.prepare_job(job_id, &project_id, cancel).await {
            Ok(Some(project)) => project,
            Ok(None) => return JobOutcome::Skipped,
            Err(error) => {
                tracing::error!(event = "job.exception", job_id, error = %error, "Unexpected job failure");
                return JobOutcome::Failed;
            }
        };
        tracing::info!(
            event = "job.started",
            job_id,
            project_id = project.id.as_str(),
            agent = text_of(&record, "agent").as_str(),
            "Job started"
        );
        let mut state = RunState {
            final_state: "failed".to_owned(),
            committed_state: None,
            outcome: None,
            changed: false,
        };
        // Held for the whole job and released after the terminal commit, before the terminal signal.
        let mut session_guard = None;
        let outcome = self
            .run_inner(
                job_id,
                &record,
                &project,
                cancel,
                &mut state,
                &mut session_guard,
            )
            .await;
        let result = match outcome {
            Ok(JobOutcome::Skipped) => JobOutcome::Skipped,
            Ok(finished) => finished,
            Err(error) => {
                drop(session_guard.take());
                self.finish_failed_job(job_id, &error, &mut state).await
            }
        };
        drop(session_guard);
        let completed = self.database.job(job_id).await.ok().flatten();
        tracing::info!(
            event = "job.finished",
            job_id,
            project_id = project_id.as_str(),
            state = completed
                .map_or("unknown".to_owned(), |job| job.state.to_string())
                .as_str(),
            duration_ms = (started_at.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
            "Job finished"
        );
        result
    }

    async fn run_inner(
        &self,
        job_id: &str,
        record: &Row,
        project: &ProjectView,
        cancel: &CancelToken,
        state: &mut RunState,
        session_guard: &mut Option<crate::runner::targets::SessionGuard>,
    ) -> Result<JobOutcome, ExecError> {
        let root = PathBuf::from(&project.root);
        let scoped_session = job_session_key(record);
        let agent = text_of(record, "agent");
        let Some(guard) = self
            .targets
            .pool
            .hold_session(&project.id, &scoped_session, &agent, cancel)
            .await
        else {
            // Cancelled or shut down while queued behind the session. The job keeps its queued row.
            return Ok(JobOutcome::Skipped);
        };
        *session_guard = Some(guard);
        if !self.database.start_job(job_id).await? {
            // Cancel won the queued-to-running transition. It owns the terminal state and publication.
            return Ok(JobOutcome::Skipped);
        }
        self.started(job_id);
        self.notify(job_id).await;
        let cwd = match self.job_cwd(job_id, record, &root).await {
            Ok(cwd) => cwd,
            Err(error) => {
                // The workspace build runs before the first attempt, so no attempt row exists. The failure is
                // the request's.
                let committed = self.failure_state(cancel);
                state.committed_state = Some(committed.to_owned());
                let message = error.to_string();
                let fatal = if cancel.is_cancelled() {
                    DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled")
                } else {
                    DriverResult::new(
                        DriverOutcome::RequestFatal,
                        "",
                        "",
                        message.clone(),
                        "workspace_build",
                    )
                };
                let outcome = attempt_outcome(&fatal, None, None, None, false, &[]);
                let mut finish = finish_with(&outcome);
                finish.error = message;
                let changed = self.database.finish_job(job_id, committed, finish).await?;
                drop(session_guard.take());
                self.terminal(job_id, committed, changed).await;
                self.notify(job_id).await;
                return Ok(JobOutcome::Finished {
                    state: committed.to_owned(),
                    changed,
                });
            }
        };
        let plan_value: Value = serde_json::from_str(&text_of(record, "plan_json"))
            .map_err(|error| ExecError::new(error.to_string()))?;
        let plan =
            parse_execution_plan(&plan_value).map_err(|error| ExecError::new(error.to_string()))?;
        let fresh = record.get("fresh").and_then(Value::as_i64).unwrap_or(0) != 0;
        let execution = self
            .targets
            .execute(ExecuteParams {
                job_id: job_id.to_owned(),
                project: project.clone(),
                agent: agent.clone(),
                session: text_of(record, "session"),
                plan,
                prompt: text_of(record, "prompt"),
                cwd: cwd.clone(),
                cancel: cancel.clone(),
                fresh,
                phase: record.get("phase").and_then(Value::as_i64),
                session_key: Some(scoped_session.clone()),
            })
            .await?;
        state.outcome = Some(execution.outcome.clone());
        if execution.result.outcome != DriverOutcome::Success || cancel.is_cancelled() {
            let failed = self.failure_state(cancel);
            state.final_state = failed.to_owned();
            let mut finish = finish_with(&execution.outcome);
            finish.error = if execution.result.error.is_empty() {
                execution.result.outcome.as_str().to_owned()
            } else {
                execution.result.error.clone()
            };
            finish.next_target = execution.next_target.clone().unwrap_or_default();
            let changed = self.database.finish_job(job_id, failed, finish).await?;
            state.committed_state = Some(failed.to_owned());
            drop(session_guard.take());
            self.terminal(job_id, failed, changed).await;
            self.notify(job_id).await;
            return Ok(JobOutcome::Finished {
                state: failed.to_owned(),
                changed,
            });
        }
        self.final_handoff(job_id, project, record, &cwd).await;
        let changed = self
            .finish_success(job_id, project, record, &execution)
            .await?;
        state.committed_state = Some("succeeded".to_owned());
        state.changed = changed;
        drop(session_guard.take());
        self.terminal(job_id, "succeeded", changed).await;
        self.notify(job_id).await;
        Ok(JobOutcome::Finished {
            state: "succeeded".to_owned(),
            changed,
        })
    }

    /// The ready workspace of a phase job on a `workspaces` board, recorded on the job. Else the checkout.
    async fn job_cwd(&self, job_id: &str, record: &Row, root: &Path) -> Result<PathBuf, ApiError> {
        let board_id = text_of(record, "board_id");
        let phase = record.get("phase").and_then(Value::as_i64);
        let (Some(workspaces), Some(phase), false) = (&self.workspaces, phase, board_id.is_empty())
        else {
            return Ok(root.to_path_buf());
        };
        let board = self
            .database
            .board_by_id(&board_id)
            .await
            .map_err(crate::runner::api_error)?;
        let Some(board) = board else {
            return Ok(root.to_path_buf());
        };
        if board.state.get("parallel").and_then(Value::as_str) != Some("workspaces") {
            return Ok(root.to_path_buf());
        }
        let path = workspaces.prepare(&board_id, phase).await?;
        self.database
            .set_job_workspace_root(job_id, &path.to_string_lossy())
            .await
            .map_err(crate::runner::api_error)?;
        Ok(path)
    }

    /// Write one more handoff for a succeeded worker job that ran in a phase workspace.
    ///
    /// It runs before the terminal commit, so a Coordinator that sees the job succeeded also sees the handoff. A
    /// failure is logged and posted as a note. It never fails the job.
    async fn final_handoff(&self, job_id: &str, project: &ProjectView, record: &Row, cwd: &Path) {
        let root = PathBuf::from(&project.root);
        let board_id = text_of(record, "board_id");
        let phase = record.get("phase").and_then(Value::as_i64);
        let (Some(handoffs), Some(phase)) = (&self.handoffs, phase) else {
            return;
        };
        if self.workspaces.is_none()
            || text_of(record, "agent") != "worker"
            || cwd == root
            || board_id.is_empty()
        {
            return;
        }
        let failure = match self.database.board_by_id(&board_id).await {
            Ok(None) => return,
            Ok(Some(_)) => {
                let config = self.targets.config();
                match handoffs
                    .final_handoff(&board_id, phase, job_id, &root, &config)
                    .await
                {
                    Ok(()) => return,
                    Err(message) => message,
                }
            }
            Err(error) => error.to_string(),
        };
        tracing::warn!(
            event = "job.final_handoff_failed",
            job_id,
            error = failure.as_str(),
            "Final handoff failed"
        );
        let _ = self
            .database
            .add_post(
                &board_id,
                NewPost {
                    phase: Some(phase),
                    author_kind: "job".to_owned(),
                    author_job_id: Some(job_id.to_owned()),
                    kind: "note".to_owned(),
                    body: format!(
                        "The server could not write the final handoff of phase {phase}: {failure}"
                    ),
                    mentions: vec!["role:coordinator".to_owned()],
                },
            )
            .await;
    }

    /// The project of a queued job, or `None` when the job must not run.
    async fn prepare_job(
        &self,
        job_id: &str,
        project_id: &str,
        cancel: &CancelToken,
    ) -> Result<Option<ProjectView>, StoreError> {
        if self.closing() {
            // A reserved but undispatched queue item remains durable for restart.
            return Ok(None);
        }
        if cancel.is_cancelled() {
            let state = if self.closing() {
                "interrupted"
            } else {
                "cancelled"
            };
            let finish = FinishJob {
                error: "cancelled before execution".to_owned(),
                ..FinishJob::default()
            };
            self.finish_reporting(job_id, state, true, finish).await?;
            return Ok(None);
        }
        let project = self.database.project(project_id).await?;
        if project.is_none() {
            let finish = FinishJob {
                error: "Project was removed".to_owned(),
                ..FinishJob::default()
            };
            self.finish_reporting(job_id, "failed", true, finish)
                .await?;
        }
        Ok(project)
    }

    async fn finish_success(
        &self,
        job_id: &str,
        project: &ProjectView,
        record: &Row,
        execution: &TargetExecutionResult,
    ) -> Result<bool, StoreError> {
        let outcome = &execution.outcome;
        if record.get("fresh").and_then(Value::as_i64).unwrap_or(0) != 0 {
            let scoped_session = if execution.scoped_session.is_empty() {
                job_session_key(record)
            } else {
                execution.scoped_session.clone()
            };
            return self
                .database
                .finish_fresh_job_success(FreshSuccess {
                    job_id: job_id.to_owned(),
                    project_id: project.id.clone(),
                    session: scoped_session,
                    agent: text_of(record, "agent"),
                    target: execution.target_id.clone(),
                    target_key: if execution.session_key.is_empty() {
                        execution.target_key.clone()
                    } else {
                        execution.session_key.clone()
                    },
                    backend_session_id: execution.result.session_id.clone(),
                    text: execution.result.text.clone(),
                    failure_kind: outcome.failure_kind.map(str::to_owned),
                    model: outcome.model.clone(),
                    duration_ms: outcome.duration_ms,
                    tokens: tokens_of(outcome),
                    attempts: None,
                    replay_safe: outcome.replay_safe,
                })
                .await;
        }
        let mut finish = finish_with(outcome);
        finish.result = execution.result.text.clone();
        finish.target = execution.target_id.clone();
        self.database.finish_job(job_id, "succeeded", finish).await
    }

    /// Commit a failure that the run did not commit, with the outcome that the failure carries.
    async fn finish_failed_job(
        &self,
        job_id: &str,
        error: &ExecError,
        state: &mut RunState,
    ) -> JobOutcome {
        if let Some(committed) = &state.committed_state {
            tracing::warn!(
                event = "job.post_terminal_failed",
                job_id,
                state = committed.as_str(),
                error = %error,
                "Post-terminal job operation failed"
            );
            return JobOutcome::Finished {
                state: committed.clone(),
                changed: state.changed,
            };
        }
        let outcome = error
            .outcome
            .as_deref()
            .cloned()
            .or_else(|| state.outcome.clone())
            .unwrap_or_else(|| {
                let result = DriverResult::new(
                    DriverOutcome::RequestFatal,
                    "",
                    "",
                    error.message.clone(),
                    "execution_error",
                );
                attempt_outcome(&result, None, None, None, false, &[])
            });
        tracing::error!(event = "job.exception", job_id, error = %error, "Unexpected job failure");
        let mut finish = finish_with(&outcome);
        finish.error = error.message.clone();
        match self
            .finish_reporting(job_id, &state.final_state, true, finish)
            .await
        {
            Ok(changed) => JobOutcome::Finished {
                state: state.final_state.clone(),
                changed,
            },
            Err(commit_error) => {
                tracing::error!(event = "job.exception", job_id, error = %commit_error, "Unexpected job failure");
                JobOutcome::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    use serde_json::json;

    use super::*;
    use crate::runner::attempts::harness::*;
    use crate::runner::submission::SubmitRequest;
    use crate::runner::{RunnerOptions, run_job, run_job_with};
    use crate::store::boards::PostQuery;

    type Terminals = Arc<Mutex<Vec<(String, String, bool)>>>;

    /// The calls of the callbacks and of the notifier of one runner.
    #[derive(Clone, Default)]
    struct Spy {
        started: Arc<Mutex<Vec<String>>>,
        terminal: Terminals,
        notified: Arc<Mutex<Vec<String>>>,
    }

    struct SpyNotifier {
        notified: Arc<Mutex<Vec<String>>>,
        fails: bool,
    }

    impl JobNotifier for SpyNotifier {
        fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            self.notified.lock().unwrap().push(job_id.to_owned());
            let fails = self.fails;
            Box::pin(async move {
                if fails {
                    Err("notifier is down".to_owned())
                } else {
                    Ok(())
                }
            })
        }
    }

    impl Spy {
        fn options(&self, notifier_fails: bool) -> RunnerOptions {
            let started = self.started.clone();
            let terminal = self.terminal.clone();
            RunnerOptions {
                notifier: Some(Arc::new(SpyNotifier {
                    notified: self.notified.clone(),
                    fails: notifier_fails,
                })),
                on_started: Some(Arc::new(move |job_id| {
                    started.lock().unwrap().push(job_id.to_owned());
                })),
                on_terminal: Some(Arc::new(move |job_id, state, changed| {
                    terminal.lock().unwrap().push((job_id, state, changed));
                    Box::pin(async {})
                })),
                ..RunnerOptions::default()
            }
        }

        fn terminals(&self) -> Vec<(String, String, bool)> {
            self.terminal.lock().unwrap().clone()
        }

        fn is_quiet(&self) -> bool {
            self.started.lock().unwrap().is_empty()
                && self.terminal.lock().unwrap().is_empty()
                && self.notified.lock().unwrap().is_empty()
        }
    }

    async fn fixture_with(drivers: Arc<ScriptedDrivers>, options: RunnerOptions) -> Fixture {
        Fixture::build(drivers, |home| config_for(home, vec![target("a")]), options).await
    }

    async fn record(fixture: &Fixture, job_id: &str) -> Row {
        fixture
            .database()
            .job_record(job_id)
            .await
            .unwrap()
            .unwrap()
    }

    fn text(row: &Row, key: &str) -> String {
        text_of(row, key)
    }

    // A job starts only when it is queued.

    #[tokio::test]
    async fn a_job_that_is_not_queued_is_skipped_and_keeps_its_row() {
        let spy = Spy::default();
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = fixture_with(drivers.clone(), spy.options(false)).await;
        let first = fixture.go().await;
        assert_eq!(first.state(), "succeeded");
        let before = record(&fixture, &first.job_id).await;
        let events = spy.terminals().len();

        let again = run_job(&fixture.ctx, &first.job_id).await;

        assert_eq!(again, JobOutcome::Skipped);
        assert_eq!(record(&fixture, &first.job_id).await, before);
        assert_eq!(drivers.calls().len(), 1);
        assert_eq!(spy.terminals().len(), events);
    }

    #[tokio::test]
    async fn a_terminal_job_is_not_cancelled_or_reported_again() {
        let spy = Spy::default();
        let fixture = fixture_with(ScriptedDrivers::of(vec![ok()]), spy.options(false)).await;
        let first = fixture.go().await;
        let before = record(&fixture, &first.job_id).await;
        let terminals = spy.terminals();
        let notified = spy.notified.lock().unwrap().len();
        let cancel = CancelToken::new();
        cancel.cancel();

        let again = run_job_with(&fixture.ctx, &first.job_id, &cancel).await;

        assert_eq!(again, JobOutcome::Skipped);
        assert_eq!(record(&fixture, &first.job_id).await, before);
        assert_eq!(spy.terminals(), terminals);
        assert_eq!(spy.notified.lock().unwrap().len(), notified);
    }

    #[tokio::test]
    async fn an_unknown_job_is_skipped() {
        let spy = Spy::default();
        let fixture = fixture_with(ScriptedDrivers::of(vec![]), spy.options(false)).await;

        let outcome = run_job(&fixture.ctx, "no-such-job").await;

        assert_eq!(outcome, JobOutcome::Skipped);
        assert!(spy.is_quiet());
    }

    #[tokio::test]
    async fn a_cancelled_job_is_not_started_again() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = fixture_with(drivers.clone(), RunnerOptions::default()).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        fixture
            .database()
            .finish_job(&job_id, "cancelled", FinishJob::default())
            .await
            .unwrap();

        let outcome = run_job(&fixture.ctx, &job_id).await;

        assert_eq!(outcome, JobOutcome::Skipped);
        assert!(drivers.calls().is_empty());
        assert_eq!(text(&record(&fixture, &job_id).await, "state"), "cancelled");
    }

    // A cancel before the start.

    #[tokio::test]
    async fn a_cancel_before_the_start_cancels_the_row_and_skips_the_run() {
        let spy = Spy::default();
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = fixture_with(drivers.clone(), spy.options(false)).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let cancel = CancelToken::new();
        cancel.cancel();

        let outcome = run_job_with(&fixture.ctx, &job_id, &cancel).await;

        assert_eq!(outcome, JobOutcome::Skipped);
        let row = record(&fixture, &job_id).await;
        assert_eq!(text(&row, "state"), "cancelled");
        assert_eq!(text(&row, "error"), "cancelled before execution");
        assert!(drivers.calls().is_empty());
        assert!(spy.started.lock().unwrap().is_empty());
        assert_eq!(
            spy.terminals(),
            vec![(job_id.clone(), "cancelled".to_owned(), true)]
        );
        assert_eq!(*spy.notified.lock().unwrap(), vec![job_id]);
    }

    // The closing flag.

    #[tokio::test]
    async fn a_closing_runner_leaves_the_queued_job_for_restart() {
        let spy = Spy::default();
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = fixture_with(drivers.clone(), spy.options(false)).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        fixture.ctx.is_closing.store(true, Ordering::SeqCst);

        let outcome = run_job(&fixture.ctx, &job_id).await;

        assert_eq!(outcome, JobOutcome::Skipped);
        assert_eq!(text(&record(&fixture, &job_id).await, "state"), "queued");
        assert!(drivers.calls().is_empty());
        assert!(spy.is_quiet());
    }

    #[tokio::test]
    async fn a_closing_runner_ignores_a_cancel_and_keeps_the_job_queued() {
        let fixture = fixture_with(ScriptedDrivers::of(vec![]), RunnerOptions::default()).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        fixture.ctx.is_closing.store(true, Ordering::SeqCst);
        let cancel = CancelToken::new();
        cancel.cancel();

        let outcome = run_job_with(&fixture.ctx, &job_id, &cancel).await;

        assert_eq!(outcome, JobOutcome::Skipped);
        assert_eq!(text(&record(&fixture, &job_id).await, "state"), "queued");
    }

    #[tokio::test]
    async fn a_cancel_during_the_run_is_interrupted_while_the_runner_closes_and_cancelled_otherwise()
     {
        for (closing, expected) in [(true, "interrupted"), (false, "cancelled")] {
            let spy = Spy::default();
            let drivers = ScriptedDrivers::new(vec![Step::waiting()]);
            let fixture = Arc::new(fixture_with(drivers.clone(), spy.options(false)).await);
            let job_id = fixture.submit_job(fixture.request()).await;
            let cancel = CancelToken::new();
            let handle = fixture.spawn_job(&job_id, &cancel);
            drivers.started.notified().await;
            if closing {
                fixture.ctx.is_closing.store(true, Ordering::SeqCst);
            }
            cancel.cancel();

            let outcome = handle.await.unwrap();

            assert_eq!(
                outcome,
                JobOutcome::Finished {
                    state: expected.to_owned(),
                    changed: true
                }
            );
            assert_eq!(text(&record(&fixture, &job_id).await, "state"), expected);
            assert_eq!(
                spy.terminals(),
                vec![(job_id.clone(), expected.to_owned(), true)]
            );
        }
    }

    // The started and the terminal callbacks, and the notifier.

    #[tokio::test]
    async fn a_succeeded_job_reports_start_and_terminal_state_and_notifies_twice() {
        let spy = Spy::default();
        let fixture = fixture_with(ScriptedDrivers::of(vec![ok()]), spy.options(false)).await;

        let ran = fixture.go().await;

        assert_eq!(
            ran.outcome,
            JobOutcome::Finished {
                state: "succeeded".to_owned(),
                changed: true
            }
        );
        assert_eq!(*spy.started.lock().unwrap(), vec![ran.job_id.clone()]);
        assert_eq!(
            spy.terminals(),
            vec![(ran.job_id.clone(), "succeeded".to_owned(), true)]
        );
        // One notification for the start and one for the terminal state.
        assert_eq!(
            *spy.notified.lock().unwrap(),
            vec![ran.job_id.clone(), ran.job_id.clone()]
        );
    }

    #[tokio::test]
    async fn a_failed_job_reports_its_terminal_state_and_error() {
        let spy = Spy::default();
        let fixture = fixture_with(ScriptedDrivers::of(vec![fatal()]), spy.options(false)).await;

        let ran = fixture.go().await;

        assert_eq!(
            ran.outcome,
            JobOutcome::Finished {
                state: "failed".to_owned(),
                changed: true
            }
        );
        assert_eq!(
            spy.terminals(),
            vec![(ran.job_id.clone(), "failed".to_owned(), true)]
        );
        assert_eq!(
            text(&record(&fixture, &ran.job_id).await, "error"),
            "target is broken"
        );
    }

    #[tokio::test]
    async fn a_started_callback_that_panics_does_not_fail_the_job() {
        let options = RunnerOptions {
            on_started: Some(Arc::new(|_| panic!("the callback is broken"))),
            ..RunnerOptions::default()
        };
        let fixture = fixture_with(ScriptedDrivers::of(vec![ok()]), options).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
    }

    #[tokio::test]
    async fn a_failing_notifier_does_not_change_the_outcome() {
        let spy = Spy::default();
        let fixture = fixture_with(ScriptedDrivers::of(vec![ok()]), spy.options(true)).await;

        let ran = fixture.go().await;

        assert_eq!(
            ran.outcome,
            JobOutcome::Finished {
                state: "succeeded".to_owned(),
                changed: true
            }
        );
        assert_eq!(spy.notified.lock().unwrap().len(), 2);
        assert_eq!(spy.terminals().len(), 1);
    }

    #[tokio::test]
    async fn a_stored_plan_that_does_not_parse_fails_the_job_with_the_error() {
        let spy = Spy::default();
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = fixture_with(drivers.clone(), spy.options(false)).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let id = job_id.clone();
        fixture
            .database()
            .write(move |tx| tx.execute("UPDATE jobs SET plan_json='{broken' WHERE id=?", [id]))
            .await
            .unwrap();

        let outcome = run_job(&fixture.ctx, &job_id).await;

        assert_eq!(
            outcome,
            JobOutcome::Finished {
                state: "failed".to_owned(),
                changed: true
            }
        );
        let row = record(&fixture, &job_id).await;
        assert_eq!(text(&row, "state"), "failed");
        assert!(!text(&row, "error").is_empty());
        assert_eq!(text(&row, "failure_kind"), "request_fatal");
        assert!(drivers.calls().is_empty());
        assert_eq!(spy.terminals(), vec![(job_id, "failed".to_owned(), true)]);
    }

    // Phase workspaces and the final handoff.

    struct StubWorkspaces {
        path: PathBuf,
        fails: bool,
        prepared: Mutex<Vec<(String, i64)>>,
    }

    impl WorkspaceProvider for StubWorkspaces {
        fn prepare<'a>(
            &'a self,
            board_id: &'a str,
            phase: i64,
        ) -> BoxFuture<'a, Result<PathBuf, ApiError>> {
            self.prepared
                .lock()
                .unwrap()
                .push((board_id.to_owned(), phase));
            Box::pin(async move {
                if self.fails {
                    Err(ApiError::internal("workspace could not be built"))
                } else {
                    Ok(self.path.clone())
                }
            })
        }
    }

    /// What the handoff writer saw: the board, the phase, the job, the root, and the state of the job.
    type HandoffCall = (String, i64, String, PathBuf, String);

    #[derive(Default)]
    struct StubHandoffs {
        fails: bool,
        database: OnceLock<Arc<Database>>,
        calls: Mutex<Vec<HandoffCall>>,
    }

    impl HandoffWriter for StubHandoffs {
        fn final_handoff<'a>(
            &'a self,
            board_id: &'a str,
            phase: i64,
            job_id: &'a str,
            project_root: &'a Path,
            _config: &'a Config,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let state = match self.database.get() {
                    Some(database) => database
                        .job_record(job_id)
                        .await
                        .unwrap()
                        .map(|row| text_of(&row, "state"))
                        .unwrap_or_default(),
                    None => String::new(),
                };
                self.calls.lock().unwrap().push((
                    board_id.to_owned(),
                    phase,
                    job_id.to_owned(),
                    project_root.to_path_buf(),
                    state,
                ));
                if self.fails {
                    Err("the checkpoint is missing".to_owned())
                } else {
                    Ok(())
                }
            })
        }
    }

    struct PhaseRun {
        fixture: Fixture,
        board_id: String,
        workspaces: Arc<StubWorkspaces>,
        handoffs: Arc<StubHandoffs>,
        spy: Spy,
        workspace_dir: tempfile::TempDir,
    }

    /// A `plan` board with one phase, in the parallel mode `mode`, and a runner that has a workspace provider
    /// and a handoff writer.
    async fn phase_run(
        drivers: Arc<ScriptedDrivers>,
        mode: Option<&str>,
        workspace_fails: bool,
        handoff_fails: bool,
    ) -> PhaseRun {
        let workspace_dir = tempfile::tempdir().unwrap();
        let workspaces = Arc::new(StubWorkspaces {
            path: workspace_dir.path().to_path_buf(),
            fails: workspace_fails,
            prepared: Mutex::new(Vec::new()),
        });
        let handoffs = Arc::new(StubHandoffs {
            fails: handoff_fails,
            ..StubHandoffs::default()
        });
        let spy = Spy::default();
        let options = RunnerOptions {
            workspaces: Some(workspaces.clone()),
            handoffs: Some(handoffs.clone()),
            ..spy.options(false)
        };
        let fixture = fixture_with(drivers, options).await;
        handoffs.database.set(fixture.database().clone()).ok();
        let phases: Vec<Value> = serde_json::from_value(json!([
            {"number": 1, "title": "One", "files": ["one"], "depends_on": []}
        ]))
        .unwrap();
        let board = fixture
            .database()
            .create_board(&fixture.project.id, "plan", phases)
            .await
            .unwrap();
        if let Some(mode) = mode {
            let board = fixture
                .database()
                .write_board_state(
                    &board.id,
                    board.revision,
                    None,
                    Some(json!({"parallel": mode})),
                )
                .await
                .unwrap();
            let fields: serde_json::Map<String, Value> =
                serde_json::from_value(json!({"base_checkpoint": "cp-1"})).unwrap();
            fixture
                .database()
                .update_phase(&board.id, board.revision, 1, fields)
                .await
                .unwrap();
        }
        PhaseRun {
            fixture,
            board_id: board.id,
            workspaces,
            handoffs,
            spy,
            workspace_dir,
        }
    }

    fn phase_request(run: &PhaseRun, agent: &str) -> SubmitRequest {
        SubmitRequest {
            agent: agent.to_owned(),
            phase: Some(1),
            ..run.fixture.session_request("plan")
        }
    }

    #[tokio::test]
    async fn a_workspace_build_failure_fails_the_job_before_any_attempt() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let run = phase_run(drivers.clone(), Some("workspaces"), true, false).await;

        let ran = run.fixture.run(phase_request(&run, "worker")).await;

        assert_eq!(
            ran.outcome,
            JobOutcome::Finished {
                state: "failed".to_owned(),
                changed: true
            }
        );
        assert!(ran.rows.is_empty());
        assert!(drivers.calls().is_empty());
        let row = record(&run.fixture, &ran.job_id).await;
        assert!(text(&row, "error").contains("workspace could not be built"));
        assert_eq!(text(&row, "failure_kind"), "request_fatal");
        assert_eq!(
            run.spy.terminals(),
            vec![(ran.job_id.clone(), "failed".to_owned(), true)]
        );
        assert_eq!(run.spy.notified.lock().unwrap().len(), 2);
        assert!(run.handoffs.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_workspace_build_failure_after_a_cancel_is_cancelled() {
        let run = phase_run(
            ScriptedDrivers::of(vec![ok()]),
            Some("workspaces"),
            true,
            false,
        )
        .await;
        let job_id = run.fixture.submit_job(phase_request(&run, "worker")).await;
        // The cancel arrives while the workspace builds: the provider cancels the token.
        let cancel = CancelToken::new();
        let late = cancel.clone();
        let provider = Arc::new(CancellingWorkspaces(late));
        let mut runner = JobRunner::new(
            run.fixture.database().clone(),
            run.fixture.ctx.executor.clone(),
            run.fixture.ctx.is_closing.clone(),
        );
        runner.workspaces = Some(provider);

        let outcome = runner.run(&job_id, &cancel).await;

        assert_eq!(
            outcome,
            JobOutcome::Finished {
                state: "cancelled".to_owned(),
                changed: true
            }
        );
        assert_eq!(
            text(&record(&run.fixture, &job_id).await, "failure_kind"),
            "cancelled"
        );
    }

    struct CancellingWorkspaces(CancelToken);

    impl WorkspaceProvider for CancellingWorkspaces {
        fn prepare<'a>(
            &'a self,
            _board_id: &'a str,
            _phase: i64,
        ) -> BoxFuture<'a, Result<PathBuf, ApiError>> {
            self.0.cancel();
            Box::pin(async { Err(ApiError::internal("workspace could not be built")) })
        }
    }

    #[tokio::test]
    async fn a_phase_job_in_workspaces_mode_runs_in_its_workspace_and_records_it() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let run = phase_run(drivers, Some("workspaces"), false, false).await;

        let ran = run.fixture.run(phase_request(&run, "worker")).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            *run.workspaces.prepared.lock().unwrap(),
            vec![(run.board_id.clone(), 1)]
        );
        let row = record(&run.fixture, &ran.job_id).await;
        assert_eq!(
            PathBuf::from(text(&row, "workspace_root")),
            run.workspace_dir.path()
        );
    }

    #[tokio::test]
    async fn a_phase_job_without_workspaces_mode_runs_in_the_checkout() {
        for mode in [None, Some("sequential")] {
            let run = phase_run(ScriptedDrivers::of(vec![ok()]), mode, false, false).await;

            let ran = run.fixture.run(phase_request(&run, "worker")).await;

            assert_eq!(ran.state(), "succeeded");
            assert!(run.workspaces.prepared.lock().unwrap().is_empty());
            assert!(run.handoffs.calls.lock().unwrap().is_empty());
            let row = record(&run.fixture, &ran.job_id).await;
            assert_eq!(text(&row, "workspace_root"), "");
        }
    }

    #[tokio::test]
    async fn the_final_handoff_is_written_before_the_terminal_commit() {
        let run = phase_run(
            ScriptedDrivers::of(vec![ok()]),
            Some("workspaces"),
            false,
            false,
        )
        .await;

        let ran = run.fixture.run(phase_request(&run, "worker")).await;

        assert_eq!(ran.state(), "succeeded");
        let calls = run.handoffs.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![(
                run.board_id.clone(),
                1,
                ran.job_id.clone(),
                PathBuf::from(&run.fixture.project.root),
                "running".to_owned()
            )]
        );
    }

    #[tokio::test]
    async fn a_failed_final_handoff_posts_a_note_and_does_not_fail_the_job() {
        let run = phase_run(
            ScriptedDrivers::of(vec![ok()]),
            Some("workspaces"),
            false,
            true,
        )
        .await;

        let ran = run.fixture.run(phase_request(&run, "worker")).await;

        assert_eq!(ran.state(), "succeeded");
        let posts = run
            .fixture
            .database()
            .posts(&run.board_id, PostQuery::default())
            .await
            .unwrap();
        let notes: Vec<_> = posts.iter().filter(|post| post.kind == "note").collect();
        assert_eq!(notes.len(), 1);
        assert_eq!(
            notes[0].body,
            "The server could not write the final handoff of phase 1: the checkpoint is missing"
        );
        assert_eq!(notes[0].phase, Some(1));
        assert_eq!(notes[0].author_kind, "job");
        assert_eq!(notes[0].author_job_id.as_deref(), Some(ran.job_id.as_str()));
        assert_eq!(notes[0].mentions, vec!["role:coordinator".to_owned()]);
    }

    #[tokio::test]
    async fn no_final_handoff_for_a_job_that_is_not_a_succeeded_worker() {
        let mut seen = HashSet::new();
        // A review job, and a worker job that fails.
        for (agent, step) in [("review", ok()), ("worker", fatal())] {
            let run = phase_run(
                ScriptedDrivers::of(vec![step]),
                Some("workspaces"),
                false,
                false,
            )
            .await;

            let ran = run.fixture.run(phase_request(&run, agent)).await;

            seen.insert((agent, ran.state()));
            assert!(run.handoffs.calls.lock().unwrap().is_empty());
        }
        assert_eq!(
            seen,
            HashSet::from([
                ("review", "succeeded".to_owned()),
                ("worker", "failed".to_owned())
            ])
        );
    }
}
