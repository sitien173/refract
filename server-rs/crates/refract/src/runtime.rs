//! The wiring for durable direct-directory jobs. It constructs the parts,
//! starts and stops them, and delegates to them.
//!
//! The Rust runtime owns the task cancel path of its jobs. `cancel_job` sets the cancel token of the job. `shutdown`
//! sets the token of every job task, waits for each task, and lets the job runner mark the jobs `interrupted`.
//!
//! `RuntimeOptions` holds the parts that reach outside the daemon, each with a quiet default: the host token files, the
//! desktop notifications, the quota reader, the update source, and the Telegram relay. `service.rs` sets them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use refract_agent_cli::transport::BoxFuture;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::config::catalog::Catalog;
use crate::models::{
    ActionResult, ApiError, ConfigHealth, DaemonStatus, DaemonStatusResult, ErrorCode, JobState,
    JobView, LIST_JOB_ID_ACTION, ProjectView, TargetView, UNKNOWN_JOB_MESSAGE,
};
use crate::runner::api_error;
use crate::runner::attempts::{AskRegistry as AttemptAskRegistry, EnvResolver, TargetExecutor};
use crate::runner::drivers::{DriverRegistry, Drivers};
use crate::runner::jobs::{JobRunner, TerminalCallback};
use crate::runner::notify::{DesktopNotifier, JobNotifier, notify_job};
use crate::runner::projects::resolve_project;
use crate::runner::recovery::recover_interrupted;
use crate::runner::routing::QuotaReader;
use crate::runner::session_scope::job_session_key;
use crate::runner::submission::{Admission, HostOpen, SubmitRequest};
use crate::scheduling::asks::{AskRegistry, Clock, answer_job, monotonic_clock};
use crate::scheduling::cancellation::{CancelStatus, Canceller, NotifyFn};
use crate::scheduling::hub::Hub;
use crate::scheduling::progress::{ProgressBoard, ProgressStep, now_secs, repo_compare_key};
use crate::scheduling::retention::{self, RetentionSweep};
use crate::scheduling::scheduler::{ProjectScheduler, RunJob};
use crate::scheduling::session_asks::{SessionAsk, SessionAskRegistry};
use crate::scheduling::transcripts::{seconds_since_agent_activity, session_transcript};
use crate::scheduling::updates::{UpdateNotifier, UpdateSource};
use crate::scheduling::waiting::{WaitResult, wait_jobs};
use crate::store::{Database, py_strip, text_of};

pub const SESSION_ASK_SWEEP_INTERVAL_S: f64 = 1.0;
pub const HOST_LEASE_SWEEP_INTERVAL_S: f64 = 1.0;
pub const HOST_CLOSE_STATES: [&str; 2] = ["succeeded", "failed"];
const HOST_TOKEN_FILE_ERROR: &str = "The host token file could not be written.";

/// The token files of the host jobs. The MCP phase supplies the real files. A host token lives in memory only, so
/// no token file survives a start.
pub trait HostTokenFiles: Send + Sync {
    fn write_token(&self, home: &Path, job_id: &str, token: &str) -> std::io::Result<()>;
    fn remove_token(&self, home: &Path, job_id: &str);
    fn purge_tokens(&self, home: &Path);
}

struct NoHostTokenFiles;

impl HostTokenFiles for NoHostTokenFiles {
    fn write_token(&self, _home: &Path, _job_id: &str, _token: &str) -> std::io::Result<()> {
        Ok(())
    }
    fn remove_token(&self, _home: &Path, _job_id: &str) {}
    fn purge_tokens(&self, _home: &Path) {}
}

/// Shows the desktop notification of a due session ask. It may block.
pub trait SessionAskNotifier: Send + Sync {
    /// Return false when the notification could not be shown.
    fn send(&self, kind: &str, project_name: &str) -> bool;
}

/// The Telegram relay of the session asks. The Telegram phase supplies it.
pub trait SessionAskRelay: Send + Sync {
    fn start(&self) -> BoxFuture<'_, ()>;
    fn stop(&self) -> BoxFuture<'_, ()>;
    fn on_due(&self, ask: &SessionAsk);
}

/// Builds the relay over the session asks of the runtime.
pub type RelayFactory =
    Arc<dyn Fn(Arc<SessionAskRegistry>) -> Arc<dyn SessionAskRelay> + Send + Sync>;

/// Receives the configuration after each reload.
pub type ReloadHook = Arc<dyn Fn(&Config) + Send + Sync>;

struct NoDesktop;

impl DesktopNotifier for NoDesktop {
    fn send(&self, _job: &JobView, _project_name: &str) -> bool {
        true
    }
}

struct NoSessionNotifier;

impl SessionAskNotifier for NoSessionNotifier {
    fn send(&self, _kind: &str, _project_name: &str) -> bool {
        true
    }
}

struct NoopNotifier;

impl JobNotifier for NoopNotifier {
    fn notify<'a>(&'a self, _job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// The parts that a caller can replace. Every field has a default.
#[derive(Default)]
pub struct RuntimeOptions {
    pub drivers: Option<Arc<dyn Drivers>>,
    /// Tells the resource subscribers that a job changed.
    pub notifier: Option<Arc<dyn JobNotifier>>,
    pub desktop: Option<Arc<dyn DesktopNotifier>>,
    pub session_ask_notifier: Option<Arc<dyn SessionAskNotifier>>,
    pub quota_reader: Option<QuotaReader>,
    pub host_tokens: Option<Arc<dyn HostTokenFiles>>,
    pub update_source: Option<Arc<dyn UpdateSource>>,
    pub relay: Option<RelayFactory>,
    pub on_reload: Option<ReloadHook>,
    /// The seconds after completion and after the last update at which a progress snapshot expires.
    pub progress_expiry: Option<(f64, f64)>,
    pub retention_interval: Option<Duration>,
    pub sweep_interval: Option<Duration>,
    /// The clock of the session ask registry, in seconds. A test replaces it to move time.
    pub session_ask_clock: Option<Clock>,
}

/// What `shutdown_if_idle` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownReport {
    pub stopping: bool,
    pub running: i64,
    pub queued: i64,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unknown_job() -> ApiError {
    ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE).with_next_action(LIST_JOB_ID_ACTION)
}

/// The notifier that the runner and the canceller call. It reaches the runtime through a weak reference.
struct RuntimeNotifier {
    runtime: Weak<Runtime>,
}

impl JobNotifier for RuntimeNotifier {
    fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let Some(runtime) = self.runtime.upgrade() {
                runtime.notify_job(job_id).await;
            }
            Ok(())
        })
    }
}

pub struct Runtime {
    pub config: Arc<Config>,
    home: PathBuf,
    pub database: Arc<Database>,
    pub hub: Arc<Hub>,
    pub progress_board: ProgressBoard,
    progress_timers: Mutex<HashMap<String, JoinHandle<()>>>,
    pub ask_registry: Arc<AskRegistry>,
    pub session_asks: Arc<SessionAskRegistry>,
    session_asks_task: Mutex<Option<JoinHandle<()>>>,
    host_lease_task: Mutex<Option<JoinHandle<()>>>,
    session_ask_notifications: Mutex<HashMap<u64, JoinHandle<()>>>,
    notification_ids: AtomicU64,
    relay: Option<Arc<dyn SessionAskRelay>>,
    closing: Arc<AtomicBool>,
    /// The admission lock. Admission holds it from the closing check to the job row, so `shutdown_if_idle` cannot
    /// latch between the two.
    lock: Arc<tokio::sync::Mutex<()>>,
    /// The projects with a checkpoint restore in progress. Admission refuses their jobs.
    restoring: Arc<Mutex<HashSet<String>>>,
    /// The jobs whose terminal transition the runner reported. `publish_terminal` publishes only for these.
    terminal_jobs: Mutex<HashSet<String>>,
    notifier: Arc<dyn JobNotifier>,
    desktop: Arc<dyn DesktopNotifier>,
    session_ask_notifier: Arc<dyn SessionAskNotifier>,
    host_tokens: Arc<dyn HostTokenFiles>,
    pub catalogs: Arc<Mutex<Catalog>>,
    pub drivers: Arc<dyn Drivers>,
    pub target_executor: Arc<TargetExecutor>,
    pub runner: Arc<JobRunner>,
    pub scheduler: Arc<ProjectScheduler>,
    pub admission: Arc<Admission>,
    pub canceller: Arc<Canceller>,
    retention: RetentionSweep,
    update_notifier: UpdateNotifier,
    sweep_interval: Duration,
    me: Weak<Runtime>,
}

struct NoUpdates;

impl UpdateSource for NoUpdates {
    fn update_check_disabled(&self) -> bool {
        true
    }
    fn run_check(&self, _home: &Path) {}
    fn read_update_status(&self, _home: &Path) -> Option<String> {
        None
    }
    fn claim_update_notification(&self, _home: &Path, _version: &str) -> bool {
        false
    }
    fn send_update_notification(&self, _version: &str) -> bool {
        false
    }
}

/// The answer to a submit call.
#[derive(Debug)]
pub struct Submission {
    pub job_id: String,
    pub state: JobState,
    /// The job before it started.
    pub job: Option<JobView>,
}

impl Runtime {
    /// Build the runtime over the database in `home`, then start it: recover the jobs that a previous daemon left
    /// running, start the scheduler and the sweeps, and queue the jobs that wait.
    pub async fn start(config: Config, home: PathBuf) -> Result<Arc<Runtime>, ApiError> {
        Self::start_with(config, home, RuntimeOptions::default()).await
    }

    pub async fn start_with(
        config: Config,
        home: PathBuf,
        options: RuntimeOptions,
    ) -> Result<Arc<Runtime>, ApiError> {
        let runtime = Self::build(config, home, options)?;
        runtime.start_services().await?;
        Ok(runtime)
    }

    /// Construct the parts without starting any of them.
    pub fn build(
        config: Config,
        home: PathBuf,
        options: RuntimeOptions,
    ) -> Result<Arc<Runtime>, ApiError> {
        std::fs::create_dir_all(&home).map_err(|error| ApiError::internal(error.to_string()))?;
        let database = Arc::new(
            Database::open(&config.database_path())
                .map_err(|error| ApiError::internal(error.to_string()))?,
        );
        let config = Arc::new(config);
        let max_jobs = usize::try_from(config.max_jobs.max(1)).unwrap_or(1);
        let sweep_interval = options
            .sweep_interval
            .unwrap_or_else(|| Duration::from_secs_f64(SESSION_ASK_SWEEP_INTERVAL_S));
        Ok(Arc::new_cyclic(|me: &Weak<Runtime>| {
            let hub = Hub::new();
            let closing = Arc::new(AtomicBool::new(false));
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            let restoring: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
            let ask_registry = AskRegistry::new(database.clone(), hub.clone());
            let session_asks = SessionAskRegistry::with_clock(
                hub.clone(),
                config.session_ask_timeout_s,
                options
                    .session_ask_clock
                    .clone()
                    .unwrap_or_else(monotonic_clock),
            );
            let reload = me.clone();
            let on_reload = options.on_reload.clone();
            let catalogs = Arc::new(Mutex::new(Catalog::new(
                (*config).clone(),
                move |catalog| {
                    if let Some(on_reload) = &on_reload {
                        on_reload(catalog);
                    }
                    if let Some(runtime) = reload.upgrade() {
                        runtime
                            .target_executor
                            .pool
                            .refresh_configuration(Arc::new(catalog.clone()));
                    }
                },
            )));
            let resolver_catalogs = catalogs.clone();
            let environment_resolver: EnvResolver = Arc::new(move |project, target_id| {
                let mut catalogs = locked(&resolver_catalogs);
                catalogs
                    .resolve_target_environment(project, target_id)
                    .map(|(env, revision)| (env.into_iter().collect(), revision))
                    .map_err(|error| error.to_string())
            });
            let drivers: Arc<dyn Drivers> = options
                .drivers
                .clone()
                .unwrap_or_else(|| Arc::new(DriverRegistry::new()));
            let ask_for_attempts: Arc<dyn AttemptAskRegistry> = ask_registry.clone();
            let target_executor = TargetExecutor::new(
                config.clone(),
                database.clone(),
                drivers.clone(),
                Some(ask_for_attempts),
                options.quota_reader.clone(),
                Some(environment_resolver),
            );
            let notifier: Arc<dyn JobNotifier> = options
                .notifier
                .clone()
                .unwrap_or_else(|| Arc::new(NoopNotifier));
            let runtime_notifier: Arc<dyn JobNotifier> = Arc::new(RuntimeNotifier {
                runtime: me.clone(),
            });
            let mut runner =
                JobRunner::new(database.clone(), target_executor.clone(), closing.clone());
            runner.notifier = runtime_notifier;
            let terminal = me.clone();
            let on_terminal: TerminalCallback = Arc::new(move |job_id, state, changed| {
                let runtime = terminal.upgrade();
                Box::pin(async move {
                    if let Some(runtime) = runtime {
                        runtime.job_terminal(&job_id, &state, changed).await;
                    }
                })
            });
            runner.on_terminal = Some(on_terminal);
            let started_hub = hub.clone();
            runner.on_started = Some(Arc::new(move |job_id| {
                started_hub.publish(job_id, "running")
            }));
            let runner = Arc::new(runner);
            let run_runner = me.clone();
            let run_job: RunJob = Arc::new(move |job_id, cancel| {
                let runtime = run_runner.upgrade();
                Box::pin(async move {
                    if let Some(runtime) = runtime {
                        runtime.runner.run(&job_id, cancel.token()).await;
                    }
                })
            });
            let finished = me.clone();
            let scheduler = ProjectScheduler::new(
                max_jobs,
                run_job,
                Some(Arc::new(move |job_id| {
                    if let Some(runtime) = finished.upgrade() {
                        runtime.publish_terminal(job_id);
                    }
                })),
            )
            .expect("max_jobs is at least 1");
            let restore_flags = restoring.clone();
            let mut admission = Admission::new(
                database.clone(),
                catalogs.clone(),
                lock.clone(),
                closing.clone(),
            );
            admission.is_restoring =
                Arc::new(move |project_id| locked(&restore_flags).contains(project_id));
            let cancel_notify = me.clone();
            let notify: NotifyFn = Arc::new(move |job_id| {
                let runtime = cancel_notify.upgrade();
                Box::pin(async move {
                    if let Some(runtime) = runtime {
                        runtime.notify_job(&job_id).await;
                    }
                })
            });
            let canceller = Canceller::new(
                database.clone(),
                scheduler.clone(),
                hub.clone(),
                ask_registry.clone(),
                notify,
            );
            let prune_database = database.clone();
            let prune_now: retention::PruneNow = Arc::new(move || {
                let database = prune_database.clone();
                Box::pin(async move {
                    retention::prune(&database, retention::DEFAULT_RETENTION_DAYS).await
                })
            });
            let retention = match options.retention_interval {
                Some(interval) => RetentionSweep::with_interval(prune_now, interval),
                None => RetentionSweep::new(prune_now),
            };
            let enabled = me.clone();
            let update_notifier = UpdateNotifier::new(
                home.clone(),
                options
                    .update_source
                    .clone()
                    .unwrap_or_else(|| Arc::new(NoUpdates)),
                Arc::new(move || {
                    enabled
                        .upgrade()
                        .is_some_and(|runtime| runtime.current().notifications.enabled)
                }),
            );
            let progress_board = match options.progress_expiry {
                Some((expiry, idle)) => ProgressBoard::with_expiry(expiry, idle),
                None => ProgressBoard::new(),
            };
            tracing::debug!(
                event = "runtime.initialized",
                database = config.database_path().to_string_lossy().as_ref(),
                max_jobs,
                "Runtime initialized"
            );
            Runtime {
                config: config.clone(),
                home: home.clone(),
                database: database.clone(),
                hub,
                relay: options
                    .relay
                    .as_ref()
                    .map(|relay| relay(session_asks.clone())),
                progress_board,
                progress_timers: Mutex::new(HashMap::new()),
                ask_registry,
                session_asks,
                session_asks_task: Mutex::new(None),
                host_lease_task: Mutex::new(None),
                session_ask_notifications: Mutex::new(HashMap::new()),
                notification_ids: AtomicU64::new(0),
                closing,
                lock,
                restoring,
                terminal_jobs: Mutex::new(HashSet::new()),
                notifier,
                desktop: options
                    .desktop
                    .clone()
                    .unwrap_or_else(|| Arc::new(NoDesktop)),
                session_ask_notifier: options
                    .session_ask_notifier
                    .clone()
                    .unwrap_or_else(|| Arc::new(NoSessionNotifier)),
                host_tokens: options
                    .host_tokens
                    .clone()
                    .unwrap_or_else(|| Arc::new(NoHostTokenFiles)),
                catalogs,
                drivers,
                target_executor,
                runner,
                scheduler,
                admission: Arc::new(admission),
                canceller,
                retention,
                update_notifier,
                sweep_interval,
                me: me.clone(),
            }
        }))
    }

    fn catalogs(&self) -> MutexGuard<'_, Catalog> {
        locked(&self.catalogs)
    }

    /// The current global catalog.
    pub fn current(&self) -> Arc<Config> {
        self.catalogs().current.clone()
    }

    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub fn config_health(&self) -> ConfigHealth {
        self.catalogs().health.clone()
    }

    pub async fn prune_retained_transcripts(&self, days: i64) -> Result<(), ApiError> {
        retention::prune(&self.database, days)
            .await
            .map_err(api_error)
    }

    async fn start_services(self: &Arc<Self>) -> Result<(), ApiError> {
        self.closing.store(false, Ordering::SeqCst);
        self.prune_retained_transcripts(retention::DEFAULT_RETENTION_DAYS)
            .await?;
        // Host tokens live in memory only, so no token file survives a start.
        let (tokens, home) = (self.host_tokens.clone(), self.home.clone());
        let _ = tokio::task::spawn_blocking(move || tokens.purge_tokens(&home)).await;
        let notifier = RuntimeNotifier {
            runtime: self.me.clone(),
        };
        let interrupted = recover_interrupted(&self.database, &*self.hub, &notifier)
            .await
            .map_err(api_error)?;
        for target in &self.current().targets {
            self.drivers
                .supports_structured_streaming(target, None)
                .await;
        }
        self.scheduler.start().await;
        self.retention.start();
        self.update_notifier.start();
        if let Some(relay) = &self.relay {
            relay.start().await;
        }
        *locked(&self.session_asks_task) = Some(tokio::spawn(sweep_session_asks(self.me.clone())));
        *locked(&self.host_lease_task) = Some(tokio::spawn(sweep_host_leases(self.me.clone())));
        for (job_id, _project_id) in self.database.queued_jobs().await.map_err(api_error)? {
            self.enqueue_record(&job_id).await;
        }
        tracing::info!(
            event = "scheduler.started",
            workers = self.scheduler.workers(),
            interrupted_jobs = interrupted,
            queued_jobs = self.scheduler.queued_jobs(),
            "Scheduler started"
        );
        Ok(())
    }

    /// Stop the runtime: cancel and await every job task, so each running job commits `interrupted`, then close the
    /// database.
    pub async fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let timers: Vec<JoinHandle<()>> = locked(&self.progress_timers)
            .drain()
            .map(|(_, task)| task)
            .collect();
        for timer in timers {
            timer.abort();
        }
        self.hub.wake(None);
        self.retention.stop().await;
        self.update_notifier.stop().await;
        for task in [&self.session_asks_task, &self.host_lease_task] {
            let task = locked(task).take();
            if let Some(task) = task {
                task.abort();
                let _ = task.await;
            }
        }
        if let Some(relay) = &self.relay {
            relay.stop().await;
        }
        let pending: Vec<JoinHandle<()>> = locked(&self.session_ask_notifications)
            .drain()
            .map(|(_, task)| task)
            .collect();
        for task in pending {
            task.abort();
            let _ = task.await;
        }
        self.scheduler.close().await;
        self.canceller.drain().await;
        self.database.close();
        tracing::info!(event = "scheduler.stopped", "Scheduler stopped");
    }

    /// Notify the resource subscribers and send the desktop notification of a terminal job.
    pub async fn notify_job(&self, job_id: &str) {
        let catalog = self.current();
        notify_job(
            &self.database,
            &catalog.notifications,
            &*self.notifier,
            &self.desktop,
            job_id,
        )
        .await;
    }

    async fn notify_session_ask(&self, kind: String, project_name: String) {
        let notifier = self.session_ask_notifier.clone();
        let sent = tokio::task::spawn_blocking(move || notifier.send(&kind, &project_name)).await;
        if !matches!(sent, Ok(true)) {
            tracing::warn!(
                event = "session_ask.desktop_notification_failed",
                "Desktop notification failed"
            );
        }
    }

    /// Mark each host job past its lease `interrupted` and return the IDs that this call moved.
    pub async fn expire_host_leases(&self) -> Result<Vec<String>, ApiError> {
        for check in self.ask_registry.lease_checks() {
            let transcript = check.transcript.clone();
            let age =
                tokio::task::spawn_blocking(move || seconds_since_agent_activity(&transcript))
                    .await
                    .ok()
                    .flatten();
            if let Some(age) = age {
                self.ask_registry.renew_from_activity(&check, age);
            }
        }
        let mut expired = Vec::new();
        for job_id in self.ask_registry.expired_jobs() {
            if self
                .finish_host(
                    &job_id,
                    "interrupted",
                    "",
                    "The host job lease expired.",
                    "",
                )
                .await?
            {
                tracing::info!(
                    event = "host_job.expired",
                    job_id = job_id.as_str(),
                    "Host job lease expired"
                );
                expired.push(job_id);
            }
        }
        Ok(expired)
    }

    /// Queue the job. Return the job as it was before the scheduler could start it, so the answer to a submit call does
    /// not depend on how fast the job starts.
    async fn enqueue_record(&self, job_id: &str) -> Option<JobView> {
        let record = match self.database.job_record(job_id).await {
            Ok(Some(record)) if text_of(&record, "state") == "queued" => record,
            _ => return None,
        };
        let job = self.database.job(job_id).await.ok().flatten();
        let key = vec![
            text_of(&record, "project_id").to_owned(),
            job_session_key(&record),
            text_of(&record, "agent").to_owned(),
        ];
        self.scheduler.enqueue(job_id, Some(key));
        self.hub.publish(job_id, "queued");
        job
    }

    async fn job_terminal(&self, job_id: &str, state: &str, changed: bool) {
        // The runner has committed and left its session lock. Free the slot now. `publish_terminal` publishes
        // `terminal` once the run callback returns, after the notification.
        if changed
            && state == "succeeded"
            && let Ok(Some(record)) = self.database.job_record(job_id).await
            && record.get("board_id").is_some_and(|board| !board.is_null())
        {
            self.hub.publish("", "board");
        }
        locked(&self.terminal_jobs).insert(job_id.to_owned());
        self.scheduler.complete(job_id);
    }

    /// The scheduler callback. It publishes only when the runner reported a terminal transition for this job.
    fn publish_terminal(&self, job_id: &str) {
        if locked(&self.terminal_jobs).remove(job_id) {
            self.hub.publish(job_id, "terminal");
        }
    }

    pub async fn resolve_project(&self, path: &str) -> Result<ProjectView, ApiError> {
        resolve_project(&self.database, &self.current(), path).await
    }

    /// Record the latest Coordinator progress snapshot for `root` and schedule its expiry.
    pub fn publish_progress(
        self: &Arc<Self>,
        root: &str,
        title: &str,
        steps: &[ProgressStep],
        now: Option<f64>,
    ) {
        let ts = now.unwrap_or_else(now_secs);
        self.progress_board.publish(root, title, steps, ts);
        self.schedule_progress_expiry(root, ts);
        self.hub.publish("", "progress");
    }

    /// Remove the snapshot of `root` when it still has `updated_at`, and signal the dashboard.
    pub fn close_progress(&self, root: &str, updated_at: &str) -> bool {
        if !self.progress_board.remove_if_matching(root, updated_at) {
            return false;
        }
        if let Some(timer) = locked(&self.progress_timers).remove(&repo_compare_key(root)) {
            timer.abort();
        }
        self.hub.publish("", "progress");
        true
    }

    /// The number of progress expiry timers.
    pub fn progress_timer_count(&self) -> usize {
        locked(&self.progress_timers).len()
    }

    fn schedule_progress_expiry(self: &Arc<Self>, root: &str, now: f64) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let key = repo_compare_key(root);
        if let Some(previous) = locked(&self.progress_timers).remove(&key) {
            previous.abort();
        }
        if self.closing() {
            return;
        }
        let Some((version, deadline)) = self.progress_board.expiry_target(root) else {
            return;
        };
        self.arm_progress_timer(root, key, version, (deadline - now).max(0.0));
    }

    fn arm_progress_timer(self: &Arc<Self>, root: &str, key: String, version: u64, delay: f64) {
        let (runtime, root, task_key) = (self.me.clone(), root.to_owned(), key.clone());
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            if let Some(runtime) = runtime.upgrade() {
                runtime.on_progress_expiry(&root, &task_key, version);
            }
        });
        locked(&self.progress_timers).insert(key, timer);
    }

    fn on_progress_expiry(self: &Arc<Self>, root: &str, key: &str, expected_version: u64) {
        locked(&self.progress_timers).remove(key);
        if self.closing() {
            return;
        }
        let (expired, remaining) =
            self.progress_board
                .expire_if_matching(root, expected_version, now_secs());
        // A snapshot read can prune the entry before this timer fires, so signal in that case too.
        if expired || remaining <= 0.0 {
            self.hub.publish("", "progress");
            return;
        }
        self.arm_progress_timer(root, key.to_owned(), expected_version, remaining);
    }

    /// Admit a job and queue it. The admission and the queueing run detached, so a dropped request never leaves a
    /// committed job undispatched.
    pub async fn submit(
        self: &Arc<Self>,
        mut request: SubmitRequest,
    ) -> Result<Submission, ApiError> {
        let job_id = uuid::Uuid::new_v4().to_string();
        request.job_id.clone_from(&job_id);
        let runtime = self.clone();
        let id = job_id.clone();
        let admitted = tokio::spawn(async move {
            let prepared = runtime.admission.prepare(&request).await;
            (prepared, runtime.enqueue_record(&id).await)
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
        let (prepared, job) = admitted;
        let (project, agent, profile) = prepared?;
        self.notify_job(&job_id).await;
        tracing::info!(
            event = "job.queued",
            project_id = project.id.as_str(),
            job_id = job_id.as_str(),
            agent = agent.as_str(),
            profile = profile.as_str(),
            "Job queued"
        );
        Ok(Submission {
            job_id,
            state: JobState::Queued,
            job,
        })
    }

    /// Run `restore` while the project has no queued or running checkout job. Admission refuses the project until
    /// it ends.
    pub async fn restore_checkpoint<R: Send + 'static>(
        &self,
        project_id: &str,
        restore: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, ApiError> {
        struct Restoring(Arc<Mutex<HashSet<String>>>, String);
        impl Drop for Restoring {
            fn drop(&mut self) {
                locked(&self.0).remove(&self.1);
            }
        }
        let _restoring = {
            let _lock = self.lock.lock().await;
            let active = self
                .database
                .checkout_job_active(project_id)
                .await
                .map_err(api_error)?;
            let mut restoring = locked(&self.restoring);
            if active || restoring.contains(project_id) {
                return Err(ApiError::new(
                    ErrorCode::InvalidState,
                    "A checkout job of this project is queued or running, or another restore is running.",
                )
                .with_next_action("Wait for the project jobs to finish or cancel them, then restore again."));
            }
            restoring.insert(project_id.to_owned());
            Restoring(self.restoring.clone(), project_id.to_owned())
        };
        tokio::task::spawn_blocking(restore)
            .await
            .map_err(|error| ApiError::internal(error.to_string()))
    }

    /// Queue a new job that copies a terminal job. Only `target`, `fresh`, and `reasoning` can differ from the source.
    pub async fn submit_from_job(
        self: &Arc<Self>,
        from_job: &str,
        project_id: &str,
        target: &str,
        fresh: Option<bool>,
        reasoning: Option<String>,
    ) -> Result<Submission, ApiError> {
        let new_id = uuid::Uuid::new_v4().to_string();
        let runtime = self.clone();
        let (id, from, project, pinned) = (
            new_id.clone(),
            from_job.to_owned(),
            project_id.to_owned(),
            target.to_owned(),
        );
        let (prepared, job) = tokio::spawn(async move {
            let prepared = runtime
                .admission
                .prepare_from_job(&id, &from, &project, &pinned, fresh, reasoning.as_deref())
                .await;
            (prepared, runtime.enqueue_record(&id).await)
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
        prepared?;
        self.notify_job(&new_id).await;
        Ok(Submission {
            job_id: new_id,
            state: JobState::Queued,
            job,
        })
    }

    pub fn live_routing(&self, job: &JobView) -> Value {
        let kind = job.result.failure_kind.clone();
        if job.state == JobState::Succeeded {
            json!({"failure_kind": kind, "retry": {"next_target": null}})
        } else {
            // The next target is the one that the runner chose when the job finished. It never changes afterwards.
            json!({"failure_kind": kind, "retry": {"next_target": job.result.next_target}})
        }
    }

    pub async fn wait_job(&self, job_id: &str, timeout: Duration) -> Result<JobView, ApiError> {
        Ok(self.wait(&[job_id.to_owned()], timeout).await?.job)
    }

    /// Wait for the first of the jobs to be terminal or to hold an open question. A `timeout` of zero waits without
    /// a limit.
    pub async fn wait(
        &self,
        job_ids: &[String],
        timeout: Duration,
    ) -> Result<WaitResult, ApiError> {
        let closing = self.closing.clone();
        wait_jobs(
            &self.database,
            &self.hub,
            &move || closing.load(Ordering::SeqCst),
            job_ids,
            timeout,
        )
        .await
    }

    pub async fn job_answer(
        &self,
        job_id: &str,
        answer: &str,
        expected_question_id: Option<&str>,
        author_kind: &str,
    ) -> Result<ActionResult, ApiError> {
        answer_job(
            &self.database,
            &self.ask_registry,
            job_id,
            answer,
            expected_question_id,
            author_kind,
        )
        .await
    }

    /// Cancel a queued or running job. A running host job closes at once; the daemon holds no process of it.
    pub async fn cancel_job(&self, job_id: &str) -> Result<CancelStatus, ApiError> {
        if self.is_host_job(job_id).await? {
            let won = self.finish_host(job_id, "cancelled", "", "", "").await?;
            return Ok(if won {
                CancelStatus::Terminated
            } else {
                CancelStatus::AlreadyTerminal
            });
        }
        let canceller = self.canceller.clone();
        canceller.cancel_job(job_id).await
    }

    pub async fn cancel(&self, job_id: &str) -> Result<ActionResult, ApiError> {
        let status = self.cancel_job(job_id).await?;
        let job = self.database.job(job_id).await.map_err(api_error)?;
        let state = job.map_or(JobState::Cancelled, |job| job.state);
        if status == CancelStatus::AlreadyTerminal {
            return Ok(ActionResult {
                success: false,
                job_id: job_id.to_owned(),
                state,
                error: format!("Job cannot be cancelled from {state}"),
            });
        }
        Ok(ActionResult {
            success: true,
            job_id: job_id.to_owned(),
            state,
            error: String::new(),
        })
    }

    /// Open a running host job for an agent of the host and write its token file. No response or log holds the token.
    pub async fn open_host_job(&self, host: HostOpen) -> Result<JobView, ApiError> {
        let transcript = match host.transcript_path.as_str() {
            "" => None,
            text => Some(session_transcript(text).ok_or_else(|| {
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    "transcript_path must be an absolute local .jsonl path without '..'.",
                )
                .with_next_action("Pass the transcript path of the session, or an empty string.")
            })?),
        };
        let project = self.resolve_project(&host.path).await?;
        let job_id = uuid::Uuid::new_v4().to_string();
        let attempt_id = self
            .admission
            .open_host(&job_id, &project.id, &host)
            .await?;
        let lease_s = self.current().host_job_lease_s as f64;
        let token =
            self.ask_registry
                .issue_token_with(&job_id, 0.0, None, Some(attempt_id), lease_s);
        if let Some(transcript) = transcript {
            self.ask_registry.watch_transcript(&job_id, transcript);
        }
        let (files, home, id) = (self.host_tokens.clone(), self.home.clone(), job_id.clone());
        let written = tokio::task::spawn_blocking(move || files.write_token(&home, &id, &token))
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result.map_err(|error| error.to_string()));
        if written.is_err() {
            self.finish_host(&job_id, "failed", "", HOST_TOKEN_FILE_ERROR, "")
                .await?;
            return Err(ApiError::internal(HOST_TOKEN_FILE_ERROR));
        }
        self.hub.publish(&job_id, "running");
        self.hub.publish("", "board");
        let job = self
            .database
            .job(&job_id)
            .await
            .map_err(api_error)?
            .ok_or_else(unknown_job)?;
        // A cancel can end the job before its token exists. That token must not work.
        if job.state != JobState::Running {
            self.finish_host(&job_id, "cancelled", "", "", "").await?;
        }
        tracing::info!(
            event = "host_job.opened",
            project_id = project.id.as_str(),
            job_id = job_id.as_str(),
            agent = host.agent.as_str(),
            "Host job opened"
        );
        Ok(job)
    }

    /// Move a running host job to `state`, revoke its token, and delete its token file. A `model` that is not empty
    /// replaces the alias of the job.
    pub async fn close_host_job(
        &self,
        job_id: &str,
        state: &str,
        result: &str,
        model: &str,
    ) -> Result<JobView, ApiError> {
        if !HOST_CLOSE_STATES.contains(&state) {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "Invalid state {} for a host job.",
                    crate::store::repr_str(state)
                ),
            )
            .with_next_action("Pass state succeeded or failed."));
        }
        let record = self
            .database
            .job_record(job_id)
            .await
            .map_err(api_error)?
            .ok_or_else(unknown_job)?;
        if text_of(&record, "owner") != "host" {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!("Job {job_id} is not a host job."),
            )
            .with_next_action("Use cancel for a queued or running external job."));
        }
        // The reply of a failed agent is also the error, so each surface that shows failures shows it.
        let error = match state {
            "failed" if !py_strip(result).is_empty() => result,
            "failed" => "The host agent failed.",
            _ => "",
        };
        if !self
            .finish_host(job_id, state, result, error, py_strip(model))
            .await?
        {
            return Err(ApiError::new(
                ErrorCode::InvalidState,
                format!(
                    "Job {job_id} is in state '{}'.",
                    self.state_of(job_id).await?
                ),
            )
            .with_next_action("The job is already closed; do not close it again."));
        }
        self.database
            .job(job_id)
            .await
            .map_err(api_error)?
            .ok_or_else(unknown_job)
    }

    /// Whether the job runs in the host, so only the host can stop its agent.
    pub async fn is_host_job(&self, job_id: &str) -> Result<bool, ApiError> {
        let record = self.database.job_record(job_id).await.map_err(api_error)?;
        Ok(record.is_some_and(|record| text_of(&record, "owner") == "host"))
    }

    async fn state_of(&self, job_id: &str) -> Result<String, ApiError> {
        Ok(self
            .database
            .job(job_id)
            .await
            .map_err(api_error)?
            .map_or_else(|| "unknown".to_owned(), |job| job.state.to_string()))
    }

    /// Revoke the token, apply the one compare-and-set, delete the token file, and publish `terminal` on a win.
    async fn finish_host(
        &self,
        job_id: &str,
        state: &str,
        result: &str,
        error: &str,
        model: &str,
    ) -> Result<bool, ApiError> {
        self.ask_registry.revoke_token(job_id);
        let changed = self
            .database
            .finish_host_job(job_id, state, result, error, model)
            .await
            .map_err(api_error)?;
        let (files, home, id) = (
            self.host_tokens.clone(),
            self.home.clone(),
            job_id.to_owned(),
        );
        let _ = tokio::task::spawn_blocking(move || files.remove_token(&home, &id)).await;
        if changed {
            self.hub.publish(job_id, "terminal");
            if state == "succeeded" {
                self.hub.publish("", "board");
            }
        }
        Ok(changed)
    }

    pub fn status(&self) -> DaemonStatusResult {
        DaemonStatusResult {
            status: if self.closing() {
                DaemonStatus::Stopping
            } else {
                DaemonStatus::Running
            },
            workers: self.scheduler.workers() as i64,
            active_jobs: self.scheduler.active_jobs() as i64,
            queued_jobs: self.scheduler.queued_jobs() as i64,
        }
    }

    /// Close admission and report `stopping` only when no job is queued or running, or when `force` is set.
    pub async fn shutdown_if_idle(&self, force: bool) -> Result<ShutdownReport, ApiError> {
        let _lock = self.lock.lock().await;
        let counts = self.database.active_job_counts().await.map_err(api_error)?;
        let running = counts.running.max(self.scheduler.active_jobs() as i64);
        let queued = counts.queued.max(self.scheduler.queued_jobs() as i64);
        if (running > 0 || queued > 0) && !force {
            return Ok(ShutdownReport {
                stopping: false,
                running,
                queued,
            });
        }
        self.closing.store(true, Ordering::SeqCst);
        self.hub.wake(None);
        Ok(ShutdownReport {
            stopping: true,
            running,
            queued,
        })
    }

    /// Reload and publish the global runtime catalog from disk after a global mutation.
    pub fn publish_configuration(&self) -> Result<(), ApiError> {
        self.catalogs()
            .publish()
            .map_err(|error| ApiError::new(ErrorCode::ConfigInvalid, error.message().to_owned()))
    }

    pub async fn catalog_for_project(&self, project_id: &str) -> Result<Arc<Config>, ApiError> {
        let project = self
            .database
            .project(project_id)
            .await
            .map_err(api_error)?
            .ok_or_else(|| ApiError::internal(format!("Unknown project: {project_id}")))?;
        self.catalogs()
            .for_root(Path::new(&project.root))
            .map_err(|error| match error {
                crate::config::catalog::CatalogError::Config(error) => {
                    ApiError::internal(error.message().to_owned())
                }
                crate::config::catalog::CatalogError::Message(message) => {
                    ApiError::internal(message)
                }
            })
    }

    pub async fn targets(&self) -> Result<Vec<TargetView>, ApiError> {
        let catalog = self.current();
        let mut views = self
            .target_executor
            .pool
            .views(&catalog.targets)
            .await
            .map_err(api_error)?;
        for view in &mut views {
            if let Some(target) = catalog.targets.iter().find(|target| target.id == view.id) {
                view.backend.clone_from(&target.backend);
            }
        }
        Ok(views)
    }

    fn track_notification(self: &Arc<Self>, kind: String, project_name: String) {
        let id = self.notification_ids.fetch_add(1, Ordering::SeqCst);
        let runtime = self.clone();
        let task = tokio::spawn(async move {
            runtime.notify_session_ask(kind, project_name).await;
            locked(&runtime.session_ask_notifications).remove(&id);
        });
        locked(&self.session_ask_notifications).insert(id, task);
    }
}

/// Expire the lapsed session asks once a second and send the desktop notification of each due ask.
///
/// The registry publishes the hub signals. Each notification runs in its own task, so a slow notification never
/// delays the sweep.
async fn sweep_session_asks(runtime: Weak<Runtime>) {
    loop {
        let interval = match runtime.upgrade() {
            Some(runtime) => runtime.sweep_interval,
            None => return,
        };
        tokio::time::sleep(interval).await;
        let Some(runtime) = runtime.upgrade() else {
            return;
        };
        let (_, due) = runtime.session_asks.sweep();
        if let Some(relay) = &runtime.relay {
            for ask in &due {
                relay.on_due(ask);
            }
        }
        if due.is_empty() || !runtime.current().notifications.enabled {
            continue;
        }
        for ask in due {
            let name = Path::new(&ask.cwd)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            runtime.track_notification(ask.kind.as_str().to_owned(), name);
        }
    }
}

/// Expire the host jobs past their lease once a second.
async fn sweep_host_leases(runtime: Weak<Runtime>) {
    loop {
        let interval = match runtime.upgrade() {
            Some(runtime) => runtime.sweep_interval,
            None => return,
        };
        tokio::time::sleep(interval).await;
        let Some(runtime) = runtime.upgrade() else {
            return;
        };
        if let Err(error) = runtime.expire_host_leases().await {
            tracing::warn!(event = "host_job.sweep_failed", error = %error, "Host lease sweep failed");
        }
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_support {
    //! The closure-based drivers and the runtime fixture of the runtime tests.

    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::config::TargetConfig;
    use crate::runner::attempts::cancelled_result;
    use crate::runner::attempts::harness::{config_for, ok, target};
    use crate::runner::drivers::{AttemptRequest, DriverResult, ExecuteHooks};
    use refract_agent_cli::transport::CancelToken;

    /// What one call of the driver gets.
    pub struct Call {
        pub target: TargetConfig,
        pub request: AttemptRequest,
        pub hooks: ExecuteHooks,
        pub job_id: String,
    }

    pub type Behavior = Arc<dyn Fn(Call) -> BoxFuture<'static, DriverResult> + Send + Sync>;

    /// Drivers that run a closure for each call and record the calls.
    pub struct ClosureDrivers {
        behavior: Behavior,
        /// The target and the job of each call, in order.
        pub calls: Mutex<Vec<(String, String)>>,
        pub prompts: Mutex<Vec<String>>,
        pub started: tokio::sync::Notify,
        pub running: AtomicUsize,
        pub peak: AtomicUsize,
    }

    impl ClosureDrivers {
        pub fn new(
            behavior: impl Fn(Call) -> BoxFuture<'static, DriverResult> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                behavior: Arc::new(behavior),
                calls: Mutex::new(Vec::new()),
                prompts: Mutex::new(Vec::new()),
                started: tokio::sync::Notify::new(),
                running: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
            })
        }

        /// Every call succeeds at once. It ports `FakeDrivers`.
        pub fn succeeding() -> Arc<Self> {
            Self::new(|_| Box::pin(async { ok() }))
        }

        /// Every call waits for its cancel signal. It ports `BlockingDrivers`.
        pub fn blocking() -> Arc<Self> {
            Self::new(|call| {
                Box::pin(async move {
                    call.hooks.cancel.cancelled().await;
                    cancelled_result()
                })
            })
        }

        pub fn call_count(&self) -> usize {
            locked(&self.calls).len()
        }

        pub fn job_ids(&self) -> Vec<String> {
            locked(&self.calls)
                .iter()
                .map(|(_, job)| job.clone())
                .collect()
        }

        /// Wait until `count` calls have started.
        pub async fn wait_calls(&self, count: usize) {
            eventually(|| async { self.call_count() >= count }).await;
        }
    }

    impl Drivers for ClosureDrivers {
        fn available(&self, _target: &TargetConfig) -> bool {
            true
        }

        fn supports_structured_streaming<'a>(
            &'a self,
            _target: &'a TargetConfig,
            _cancel: Option<&'a CancelToken>,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }

        fn execute<'a>(
            &'a self,
            target: &'a TargetConfig,
            request: AttemptRequest,
            hooks: ExecuteHooks,
        ) -> BoxFuture<'a, DriverResult> {
            Box::pin(async move {
                let job_id = request
                    .env
                    .get("REFRACT_JOB_ID")
                    .cloned()
                    .unwrap_or_default();
                locked(&self.calls).push((target.id.clone(), job_id.clone()));
                locked(&self.prompts).push(request.prompt.clone());
                let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(running, Ordering::SeqCst);
                self.started.notify_one();
                let result = (self.behavior)(Call {
                    target: target.clone(),
                    request,
                    hooks,
                    job_id,
                })
                .await;
                self.running.fetch_sub(1, Ordering::SeqCst);
                result
            })
        }
    }

    /// A write that holds the only writer thread of the store until it is released. Calls that write queue behind it.
    pub struct ParkedWriter {
        release: std::sync::mpsc::Sender<()>,
    }

    impl ParkedWriter {
        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    /// Park the writer of the database and return when the write holds it.
    pub async fn park_writer(database: &Arc<Database>) -> ParkedWriter {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let database = database.clone();
        tokio::spawn(async move {
            let _ = database
                .write(move |_tx| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                    Ok::<(), rusqlite::Error>(())
                })
                .await;
        });
        let entered =
            tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5)))
                .await
                .unwrap();
        assert!(entered.is_ok(), "the writer was never parked");
        ParkedWriter {
            release: release_tx,
        }
    }

    /// Poll `check` until it holds. Panic after ten seconds.
    pub async fn eventually<F, Fut>(mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !check().await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the condition never held"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Host token files in `<home>/host-tokens/<job>`. The MCP phase supplies the real ones.
    pub struct FileTokens;

    impl HostTokenFiles for FileTokens {
        fn write_token(&self, home: &Path, job_id: &str, token: &str) -> std::io::Result<()> {
            let dir = home.join("host-tokens");
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(job_id), token)
        }

        fn remove_token(&self, home: &Path, job_id: &str) {
            let _ = std::fs::remove_file(home.join("host-tokens").join(job_id));
        }

        fn purge_tokens(&self, home: &Path) {
            let _ = std::fs::remove_dir_all(home.join("host-tokens"));
        }
    }

    /// The real driver registry over a fake backend CLI. It puts the folder of the fake first on the search path.
    pub struct FakeCliDrivers {
        registry: DriverRegistry,
        path: String,
    }

    impl FakeCliDrivers {
        pub fn new(bin_dir: &Path) -> Arc<Self> {
            let process_path = std::env::var("PATH").unwrap_or_default();
            let separator = if cfg!(windows) { ";" } else { ":" };
            let path = format!("{}{separator}{process_path}", bin_dir.display());
            Arc::new(Self {
                registry: DriverRegistry::new().with_search_path(path.clone()),
                path,
            })
        }
    }

    impl Drivers for FakeCliDrivers {
        fn available(&self, target: &TargetConfig) -> bool {
            self.registry.available(target)
        }

        fn supports_structured_streaming<'a>(
            &'a self,
            target: &'a TargetConfig,
            cancel: Option<&'a CancelToken>,
        ) -> BoxFuture<'a, bool> {
            Drivers::supports_structured_streaming(&self.registry, target, cancel)
        }

        fn execute<'a>(
            &'a self,
            target: &'a TargetConfig,
            mut request: AttemptRequest,
            hooks: ExecuteHooks,
        ) -> BoxFuture<'a, DriverResult> {
            request.env.insert("PATH".to_owned(), self.path.clone());
            Drivers::execute(&self.registry, target, request, hooks)
        }
    }

    /// The final line of a successful claude stream.
    pub fn claude_result_line() -> String {
        json!({"type": "result", "subtype": "success", "is_error": false, "result": "Final", "session_id": "s-1", "usage": {"input_tokens": 3, "output_tokens": 4}}).to_string()
    }

    /// One runtime over a registered project and the given drivers.
    pub struct Harness {
        pub runtime: Arc<Runtime>,
        pub project: ProjectView,
        pub drivers: Arc<dyn Drivers>,
        pub dir: tempfile::TempDir,
        pub home: PathBuf,
    }

    impl Harness {
        /// A started runtime with the default options.
        pub async fn start(drivers: Arc<dyn Drivers>) -> Self {
            Self::build(drivers, |_| {}, RuntimeOptions::default(), true).await
        }

        /// A runtime that is built and not started.
        pub async fn idle(drivers: Arc<dyn Drivers>) -> Self {
            Self::build(drivers, |_| {}, RuntimeOptions::default(), false).await
        }

        pub async fn build(
            drivers: Arc<dyn Drivers>,
            tweak: impl FnOnce(&mut Config),
            options: RuntimeOptions,
            start: bool,
        ) -> Self {
            Self::build_with(vec![target("primary")], drivers, tweak, options, start).await
        }

        /// A runtime whose profile lists `targets` in order for every agent.
        pub async fn build_with(
            targets: Vec<TargetConfig>,
            drivers: Arc<dyn Drivers>,
            tweak: impl FnOnce(&mut Config),
            mut options: RuntimeOptions,
            start: bool,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let repository = dir.path().join("repo");
            std::fs::create_dir_all(&repository).unwrap();
            let mut config = config_for(&home, targets);
            tweak(&mut config);
            options.drivers = Some(drivers.clone());
            let runtime = Runtime::build(config, home.clone(), options).unwrap();
            if start {
                runtime.start_services().await.unwrap();
            }
            let project = runtime
                .resolve_project(&repository.to_string_lossy())
                .await
                .unwrap();
            Self {
                runtime,
                project,
                drivers,
                dir,
                home,
            }
        }

        pub fn request(&self, agent: &str, prompt: &str) -> SubmitRequest {
            SubmitRequest::new(self.project.id.clone(), agent, prompt)
        }

        /// Submit a `worker` job.
        pub async fn submit(&self, prompt: &str) -> String {
            self.runtime
                .submit(self.request("worker", prompt))
                .await
                .unwrap()
                .job_id
        }

        pub async fn state(&self, job_id: &str) -> JobState {
            self.runtime
                .database
                .job(job_id)
                .await
                .unwrap()
                .unwrap()
                .state
        }

        /// Wait for the job to be terminal and return its state.
        pub async fn finish(&self, job_id: &str) -> JobState {
            self.runtime
                .wait_job(job_id, Duration::from_secs(10))
                .await
                .unwrap()
                .state
        }

        /// Mark a job `failed` in the store and free its scheduler slot.
        pub async fn fail(&self, job_id: &str) {
            self.runtime
                .database
                .finish_job(
                    job_id,
                    "failed",
                    crate::store::jobs::FinishJob {
                        target: "primary".to_owned(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            self.runtime.scheduler.complete(job_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::test_support::*;
    use super::*;

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[tokio::test]
    async fn wait_returns_a_job_that_finished_before_the_call() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        let result = tokio::time::timeout(
            secs(1),
            harness
                .runtime
                .wait(std::slice::from_ref(&id), Duration::ZERO),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.ready);
        assert_eq!(result.job.state, JobState::Succeeded);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn wait_returns_the_first_ready_job_in_input_order() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let first = harness.submit("one").await;
        let second = harness
            .runtime
            .submit(harness.request("review", "two"))
            .await
            .unwrap()
            .job_id;
        harness.finish(&first).await;
        harness.finish(&second).await;
        let result = harness
            .runtime
            .wait(&[second.clone(), first.clone()], secs(1))
            .await
            .unwrap();
        assert_eq!(result.job.id, second);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn wait_rejects_more_than_sixteen_ids() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let ids: Vec<String> = (0..17).map(|n| format!("job-{n}")).collect();
        let error = harness
            .runtime
            .wait(&ids, Duration::from_millis(10))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn wait_reports_a_job_interrupted_by_a_simulated_restart() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        harness.runtime.database.start_job(&id).await.unwrap();
        let runtime = harness.runtime.clone();
        let waiting = id.clone();
        let waiter = tokio::spawn(async move { runtime.wait(&[waiting], secs(10)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        // The restart pass marks running jobs interrupted and publishes terminal.
        harness.runtime.start_services().await.unwrap();
        let result = tokio::time::timeout(secs(5), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(result.ready);
        assert_eq!(result.job.state, JobState::Interrupted);
        // A call made after the restart sees the same state with no signal.
        let later = harness
            .runtime
            .wait(std::slice::from_ref(&id), secs(1))
            .await
            .unwrap();
        assert_eq!(later.job.state, JobState::Interrupted);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_is_published_after_the_slot_is_released() {
        let slow = ClosureDrivers::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                crate::runner::attempts::harness::ok()
            })
        });
        let harness = Harness::start(slow).await;
        let id = harness.submit("inspect").await;
        let subscription = harness.runtime.hub.subscribe([id.clone()]);
        let mut seen: Vec<usize> = Vec::new();
        for _ in 0..200 {
            subscription.wait(Some(Duration::from_millis(50))).await;
            let signals = subscription.drain();
            subscription.clear();
            for signal in signals {
                if signal.1 == "terminal" {
                    seen.push(harness.runtime.scheduler.active_jobs());
                }
            }
            if !seen.is_empty() {
                break;
            }
        }
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        assert_eq!(seen, vec![0]);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_status_terminated_for_a_queued_job() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        assert_eq!(
            harness.runtime.cancel_job(&id).await.unwrap(),
            CancelStatus::Terminated
        );
        assert_eq!(harness.state(&id).await, JobState::Cancelled);
        let result = harness
            .runtime
            .wait(std::slice::from_ref(&id), secs(1))
            .await
            .unwrap();
        assert_eq!(result.job.state, JobState::Cancelled);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_status_requested_for_a_running_job() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let id = harness.submit("block").await;
        drivers.wait_calls(1).await;
        assert_eq!(
            harness.runtime.cancel_job(&id).await.unwrap(),
            CancelStatus::Requested
        );
        assert_eq!(harness.finish(&id).await, JobState::Cancelled);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_status_already_terminal_never_overwrites() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        for _ in 0..2 {
            assert_eq!(
                harness.runtime.cancel_job(&id).await.unwrap(),
                CancelStatus::AlreadyTerminal
            );
            assert_eq!(harness.state(&id).await, JobState::Succeeded);
        }
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_of_an_unknown_job_fails() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let error = harness.runtime.cancel_job("missing").await.unwrap_err();
        assert_eq!(error.code, ErrorCode::UnknownJob);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn hub_subscribers_are_removed_after_return_timeout_and_abort() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        let hub = harness.runtime.hub.clone();

        // Timeout: the job is queued and never runs.
        let result = harness
            .runtime
            .wait(std::slice::from_ref(&id), Duration::from_millis(50))
            .await
            .unwrap();
        assert!(!result.ready);
        assert_eq!(hub.subscriber_count(), 0);

        // Abort of the waiting task.
        let (runtime, waiting) = (harness.runtime.clone(), id.clone());
        let waiter = tokio::spawn(async move { runtime.wait(&[waiting], secs(10)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(hub.subscriber_count(), 1);
        waiter.abort();
        let _ = waiter.await;
        assert_eq!(hub.subscriber_count(), 0);

        // Return: the waiter wakes on the terminal signal.
        let (runtime, waiting) = (harness.runtime.clone(), id.clone());
        let waiter = tokio::spawn(async move { runtime.wait(&[waiting], secs(10)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        harness.runtime.cancel_job(&id).await.unwrap();
        let result = tokio::time::timeout(secs(5), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(result.ready);
        assert_eq!(hub.subscriber_count(), 0);
        harness.runtime.shutdown().await;
    }

    /// Assert that a latch and the jobs that were admitted agree.
    async fn assert_latch_consistent(
        harness: &Harness,
        admitted: &[String],
        latch: &ShutdownReport,
    ) {
        let queued = harness.runtime.database.queued_jobs().await.unwrap();
        if latch.stopping {
            assert!(
                admitted.is_empty(),
                "jobs {admitted:?} admitted although the daemon latched"
            );
            assert!(queued.is_empty());
        } else {
            assert!(latch.queued + latch.running >= 1);
        }
        assert!(
            harness
                .runtime
                .database
                .interrupt_active_jobs()
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Hold the admission lock, queue the first call, then the second, and release the lock. Each waits its turn.
    async fn ordered<A, B>(
        harness: &Harness,
        first: impl std::future::Future<Output = A> + Send + 'static,
        second: impl std::future::Future<Output = B> + Send + 'static,
    ) -> (A, B)
    where
        A: Send + 'static,
        B: Send + 'static,
    {
        let lock = harness.runtime.lock.clone();
        let guard = lock.lock().await;
        let first = tokio::spawn(first);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let second = tokio::spawn(second);
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(guard);
        (first.await.unwrap(), second.await.unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_submit_that_holds_the_lock_first_makes_the_latch_report_busy() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let (runtime, request) = (harness.runtime.clone(), harness.request("advise", "hello"));
        let latcher = harness.runtime.clone();
        let (submitted, latch) = ordered(
            &harness,
            async move { runtime.submit(request).await },
            async move { latcher.shutdown_if_idle(false).await },
        )
        .await;
        let admitted = vec![submitted.unwrap().job_id];
        let latch = latch.unwrap();
        assert!(!latch.stopping);
        assert_latch_consistent(&harness, &admitted, &latch).await;
        harness.runtime.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_latch_that_holds_the_lock_first_refuses_the_submit() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let (runtime, request) = (harness.runtime.clone(), harness.request("advise", "hello"));
        let latcher = harness.runtime.clone();
        let (latch, submitted) = ordered(
            &harness,
            async move { latcher.shutdown_if_idle(false).await },
            async move { runtime.submit(request).await },
        )
        .await;
        let latch = latch.unwrap();
        assert!(latch.stopping);
        assert_eq!(submitted.unwrap_err().code, ErrorCode::DaemonStopping);
        assert_latch_consistent(&harness, &[], &latch).await;
        harness.runtime.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_retry_racing_the_latch_is_never_admitted_after_it() {
        for latch_first in [false, true] {
            let harness = Harness::idle(ClosureDrivers::succeeding()).await;
            let source = harness.submit("hello").await;
            harness.fail(&source).await;
            let (runtime, project, from) = (
                harness.runtime.clone(),
                harness.project.id.clone(),
                source.clone(),
            );
            let latcher = harness.runtime.clone();
            let retry = async move {
                runtime
                    .submit_from_job(&from, &project, "primary", None, None)
                    .await
            };
            let latch = async move { latcher.shutdown_if_idle(false).await };
            let (retried, latch) = if latch_first {
                let (latch, retried) = ordered(&harness, latch, retry).await;
                (retried, latch)
            } else {
                ordered(&harness, retry, latch).await
            };
            let latch = latch.unwrap();
            let mut admitted = Vec::new();
            match retried {
                Ok(submission) => admitted.push(submission.job_id),
                Err(error) => assert_eq!(error.code, ErrorCode::DaemonStopping),
            }
            assert_eq!(latch.stopping, latch_first);
            assert_latch_consistent(&harness, &admitted, &latch).await;
            harness.runtime.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_submit_retry_and_shutdown_never_interrupt_a_job() {
        for _ in 0..8 {
            let harness = Harness::idle(ClosureDrivers::succeeding()).await;
            let source = harness.submit("seed").await;
            harness.fail(&source).await;
            let runtime = &harness.runtime;
            // The seed job is terminal, so the daemon is idle until a racer is admitted.
            let (one, retried, two, latch) = tokio::join!(
                runtime.submit(harness.request("advise", "one")),
                runtime.submit_from_job(&source, &harness.project.id, "primary", None, None),
                runtime.submit(harness.request("advise", "two")),
                runtime.shutdown_if_idle(false),
            );
            let latch = latch.unwrap();
            let mut admitted = Vec::new();
            for outcome in [one, retried, two] {
                match outcome {
                    Ok(submission) => admitted.push(submission.job_id),
                    Err(error) => assert_eq!(error.code, ErrorCode::DaemonStopping),
                }
            }
            assert_latch_consistent(&harness, &admitted, &latch).await;
            let jobs = runtime.database.jobs(&harness.project.id).await.unwrap();
            assert!(jobs.iter().all(|job| job.state != JobState::Interrupted));
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn shutdown_if_idle_counts_queued_and_running_and_latches_when_idle() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let queued = harness.submit("queued").await;
        let busy = runtime.shutdown_if_idle(false).await.unwrap();
        assert!(!busy.stopping);
        assert!(busy.queued >= 1);
        assert_eq!(busy.running, 0);
        runtime.database.start_job(&queued).await.unwrap();
        let busy = runtime.shutdown_if_idle(false).await.unwrap();
        assert!(!busy.stopping);
        assert!(busy.running >= 1);
        // A refused latch leaves admission open.
        let again = runtime
            .submit(harness.request("advise", "still open"))
            .await
            .unwrap()
            .job_id;
        harness.fail(&queued).await;
        harness.fail(&again).await;
        runtime.scheduler.cancel(&queued);
        runtime.scheduler.cancel(&again);
        assert_eq!(
            runtime.shutdown_if_idle(false).await.unwrap(),
            ShutdownReport {
                stopping: true,
                running: 0,
                queued: 0
            }
        );
        let error = runtime
            .submit(harness.request("advise", "too late"))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DaemonStopping);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_forced_shutdown_reports_the_real_counts_and_latches_admission() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let running = harness.submit("running").await;
        runtime.database.start_job(&running).await.unwrap();
        harness.submit("queued").await;
        let latch = runtime.shutdown_if_idle(true).await.unwrap();
        assert!(latch.stopping);
        assert!(latch.running >= 1);
        assert!(latch.queued >= 1);
        let error = runtime
            .submit(harness.request("advise", "too late"))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DaemonStopping);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn active_job_counts_report_queued_and_running() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let database = &harness.runtime.database;
        let counts = |queued, running| crate::store::jobs::ActiveCounts { queued, running };
        assert_eq!(database.active_job_counts().await.unwrap(), counts(0, 0));
        let first = harness.submit("one").await;
        harness.submit("two").await;
        assert_eq!(database.active_job_counts().await.unwrap(), counts(2, 0));
        database.start_job(&first).await.unwrap();
        assert_eq!(database.active_job_counts().await.unwrap(), counts(1, 1));
        harness.fail(&first).await;
        assert_eq!(database.active_job_counts().await.unwrap(), counts(1, 0));
        harness.runtime.shutdown().await;
    }

    /// The state of a job in the database file, read through a new connection after the runtime closed its own.
    fn stored_state(config: &Config, job_id: &str) -> String {
        let connection = rusqlite::Connection::open(config.database_path()).unwrap();
        connection
            .query_row("SELECT state FROM jobs WHERE id=?", [job_id], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn a_forced_shutdown_interrupts_a_running_job_and_a_restart_keeps_it_interrupted() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let runtime = &harness.runtime;
        let id = harness.submit("long").await;
        drivers.wait_calls(1).await;
        assert_eq!(harness.state(&id).await, JobState::Running);
        assert_eq!(
            runtime.shutdown_if_idle(true).await.unwrap(),
            ShutdownReport {
                stopping: true,
                running: 1,
                queued: 0
            }
        );
        let started = Instant::now();
        runtime.shutdown().await;
        assert!(started.elapsed() < secs(5));
        let config = runtime.config.clone();
        assert_eq!(stored_state(&config, &id), "interrupted");
        assert_eq!(drivers.running.load(Ordering::SeqCst), 0);
        let restarted = Runtime::start_with(
            (*config).clone(),
            harness.home.clone(),
            RuntimeOptions {
                drivers: Some(drivers.clone()),
                ..RuntimeOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            restarted.database.job(&id).await.unwrap().unwrap().state,
            JobState::Interrupted
        );
        restarted.shutdown().await;
    }

    // ---- the stress test of the phase: parallel jobs and no SQLITE_BUSY ----

    fn session_request(harness: &Harness, number: usize) -> SubmitRequest {
        SubmitRequest {
            session: format!("session-{number}"),
            ..harness.request("worker", "stress")
        }
    }

    /// Submit `count` jobs of distinct sessions at once and wait for all of them.
    async fn run_parallel(harness: &Harness, count: usize) -> Vec<JobView> {
        let mut submissions = Vec::new();
        for number in 0..count {
            let (runtime, request) = (harness.runtime.clone(), session_request(harness, number));
            submissions.push(tokio::spawn(async move { runtime.submit(request).await }));
        }
        let mut waits = Vec::new();
        for submission in submissions {
            let id = submission.await.unwrap().unwrap().job_id;
            let runtime = harness.runtime.clone();
            waits.push(tokio::spawn(async move {
                runtime.wait_job(&id, secs(120)).await
            }));
        }
        let mut jobs = Vec::new();
        for wait in waits {
            jobs.push(wait.await.unwrap().unwrap());
        }
        jobs
    }

    fn assert_no_busy_error(jobs: &[JobView]) {
        for job in jobs {
            let error = job.result.error.to_lowercase();
            assert!(
                !error.contains("locked") && !error.contains("busy"),
                "job {} failed with a database error: {error}",
                job.id
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn thirty_two_parallel_jobs_run_at_most_eight_at_once_without_busy_errors() {
        let drivers = ClosureDrivers::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                crate::runner::attempts::harness::ok()
            })
        });
        let harness = Harness::build(
            drivers.clone(),
            |config| {
                config.max_jobs = 8;
                config.targets[0].max_concurrency = 8;
            },
            RuntimeOptions::default(),
            true,
        )
        .await;
        let jobs = run_parallel(&harness, 32).await;
        assert_eq!(jobs.len(), 32);
        assert!(jobs.iter().all(|job| job.state == JobState::Succeeded));
        assert_no_busy_error(&jobs);
        assert_eq!(drivers.call_count(), 32);
        assert_eq!(drivers.peak.load(Ordering::SeqCst), 8);
        harness.runtime.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn thirty_two_parallel_fake_cli_jobs_finish_without_busy_errors() {
        let fakes = tempfile::tempdir().unwrap();
        let bin_dir = crate::runner::test_support::stub_cli(
            fakes.path(),
            "claude",
            json!({"lines": [claude_result_line()], "sleep_s": 0.2}),
        );
        let harness = Harness::build(
            FakeCliDrivers::new(&bin_dir),
            |config| {
                config.max_jobs = 8;
                config.targets[0].max_concurrency = 8;
            },
            RuntimeOptions::default(),
            true,
        )
        .await;
        let jobs = run_parallel(&harness, 32).await;
        assert_eq!(jobs.len(), 32);
        for job in &jobs {
            assert_eq!(
                job.state,
                JobState::Succeeded,
                "job {} ended {} with {:?}",
                job.id,
                job.state,
                job.result.error
            );
        }
        assert_no_busy_error(&jobs);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_forced_shutdown_ends_the_worker_process_of_a_running_job() {
        let fakes = tempfile::tempdir().unwrap();
        let pid_file = fakes.path().join("worker.pid");
        let bin_dir = crate::runner::test_support::stub_cli(
            fakes.path(),
            "claude",
            json!({"lines": [claude_result_line()], "sleep_s": 30, "pid_file": pid_file}),
        );
        let harness = Harness::start(FakeCliDrivers::new(&bin_dir)).await;
        let id = harness.submit("long").await;
        // The fake CLI also runs for short probes that overwrite the file, so wait for a live PID.
        let mut worker_pid = 0_u32;
        for _ in 0..200 {
            let text = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = text.trim().parse::<u32>()
                && crate::runner::test_support::process_alive(pid)
            {
                worker_pid = pid;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_ne!(worker_pid, 0, "the worker never started");
        assert_eq!(harness.state(&id).await, JobState::Running);
        assert_eq!(
            harness.runtime.shutdown_if_idle(true).await.unwrap(),
            ShutdownReport {
                stopping: true,
                running: 1,
                queued: 0
            }
        );
        let started = Instant::now();
        harness.runtime.shutdown().await;
        assert!(started.elapsed() < secs(10));
        assert_eq!(stored_state(&harness.runtime.config, &id), "interrupted");
        assert!(!crate::runner::test_support::process_alive(worker_pid));
    }

    use crate::config::TargetConfig;
    use crate::runner::attempts::harness::{open_circuit, target, target_with};
    use crate::runner::drivers::{DriverOutcome, DriverResult};

    /// Drivers whose calls fail on the listed targets after a tool ran, and succeed on every other target.
    pub(super) fn outcome_drivers(failing: &[&str]) -> Arc<ClosureDrivers> {
        let failing: Vec<String> = failing.iter().map(|id| (*id).to_owned()).collect();
        ClosureDrivers::new(move |call| {
            let fails = failing.contains(&call.target.id);
            Box::pin(async move {
                if fails {
                    // A tool ran, so the attempt is not replay safe and the job ends without automatic fallback.
                    if let Some(on_event) = &call.hooks.on_event {
                        on_event(json!({"kind": "tool.started", "entity_id": "", "data": {"tool_name": "bash"}}))
                            .await;
                    }
                    return DriverResult::new(
                        DriverOutcome::TargetFatal,
                        "",
                        "",
                        "boom",
                        "target_fatal",
                    );
                }
                DriverResult::new(
                    DriverOutcome::Success,
                    format!("session-{}", call.target.id),
                    format!("done by {}", call.target.id),
                    "",
                    "",
                )
            })
        })
    }

    /// The targets `a` (codex) and `b` (claude) in profile order.
    async fn two_targets(drivers: Arc<ClosureDrivers>) -> Harness {
        Harness::build_with(
            vec![target_with("a", "codex"), target("b")],
            drivers,
            |_| {},
            RuntimeOptions::default(),
            true,
        )
        .await
    }

    fn executed(drivers: &ClosureDrivers) -> Vec<String> {
        locked(&drivers.calls)
            .iter()
            .map(|(target, _)| target.clone())
            .collect()
    }

    async fn run_advise(harness: &Harness, prompt: &str, session: &str) -> JobView {
        let request = SubmitRequest {
            session: session.to_owned(),
            ..harness.request("advise", prompt)
        };
        let id = harness.runtime.submit(request).await.unwrap().job_id;
        harness.runtime.wait_job(&id, secs(10)).await.unwrap()
    }

    async fn set_sticky(harness: &Harness, session: &str, agent: &str, target: &str) {
        let (project, session, agent, target) = (
            harness.project.id.clone(),
            session.to_owned(),
            agent.to_owned(),
            target.to_owned(),
        );
        harness
            .runtime
            .database
            .write(move |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO session_routes(project_id, session, agent, sticky_target, updated_at) VALUES (?, ?, ?, ?, 'now')",
                    [project, session, agent, target],
                )
            })
            .await
            .unwrap();
    }

    async fn sticky(harness: &Harness, session: &str, agent: &str) -> String {
        harness
            .runtime
            .database
            .sticky_target(&harness.project.id, session, agent)
            .await
            .unwrap()
    }

    async fn sql(harness: &Harness, statement: &'static str, job_id: &str) {
        let job_id = job_id.to_owned();
        harness
            .runtime
            .database
            .write(move |tx| tx.execute(statement, [job_id]))
            .await
            .unwrap();
    }

    fn target_of(harness: &Harness, id: &str) -> TargetConfig {
        harness
            .runtime
            .current()
            .targets
            .iter()
            .find(|target| target.id == id)
            .unwrap()
            .clone()
    }

    #[tokio::test]
    async fn success_records_the_sticky_target_and_the_next_submit_prefers_it() {
        let drivers = outcome_drivers(&[]);
        let harness = two_targets(drivers.clone()).await;
        set_sticky(&harness, "s", "advise", "b").await;
        let job = run_advise(&harness, "x", "s").await;
        assert_eq!(job.state, JobState::Succeeded);
        assert_eq!(job.target_id, "b");
        assert_eq!(executed(&drivers), ["b"]);
        assert_eq!(sticky(&harness, "s", "advise").await, "b");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_sticky_target_removed_from_the_profile_falls_back_to_profile_order() {
        let drivers = outcome_drivers(&[]);
        let harness = two_targets(drivers.clone()).await;
        set_sticky(&harness, "s", "advise", "gone").await;
        let job = run_advise(&harness, "x", "s").await;
        assert_eq!(executed(&drivers), ["a"]);
        assert_eq!(sticky(&harness, "s", "advise").await, "a");
        assert_eq!(job.state, JobState::Succeeded);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_sticky_target_with_an_open_circuit_falls_back_and_success_updates_it() {
        let drivers = outcome_drivers(&[]);
        let harness = two_targets(drivers.clone()).await;
        set_sticky(&harness, "s", "advise", "b").await;
        open_circuit(&harness.runtime.database, &target_of(&harness, "b")).await;
        let job = run_advise(&harness, "x", "s").await;
        assert_eq!(job.state, JobState::Succeeded);
        assert_eq!(executed(&drivers), ["a"]);
        assert_eq!(sticky(&harness, "s", "advise").await, "a");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_job_does_not_change_the_sticky_target() {
        let harness = two_targets(outcome_drivers(&["a"])).await;
        set_sticky(&harness, "s", "advise", "a").await;
        let job = run_advise(&harness, "x", "s").await;
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(sticky(&harness, "s", "advise").await, "a");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_creates_a_new_job_and_never_mutates_the_source() {
        for state in ["succeeded", "failed", "cancelled", "interrupted"] {
            let drivers = outcome_drivers(&[]);
            let harness = two_targets(drivers.clone()).await;
            let runtime = &harness.runtime;
            let source = run_advise(&harness, "original", "s").await;
            let (set_state, source_id) = (state.to_owned(), source.id.clone());
            runtime
                .database
                .write(move |tx| {
                    tx.execute("UPDATE jobs SET state=? WHERE id=?", [set_state, source_id])
                })
                .await
                .unwrap();
            let before = runtime.database.job_record(&source.id).await.unwrap();
            let path = runtime.database.result_path(&source.id);
            // The runner writes the result file after the terminal commit.
            eventually(|| async { std::fs::read(&path).is_ok_and(|bytes| bytes == b"done by a") })
                .await;

            let retried = runtime
                .submit_from_job(&source.id, &harness.project.id, "", None, None)
                .await
                .unwrap();
            let job = runtime.wait_job(&retried.job_id, secs(10)).await.unwrap();

            assert_ne!(retried.job_id, source.id, "{state}");
            assert_eq!(job.from_job, source.id);
            assert_eq!(job.state, JobState::Succeeded);
            assert_eq!(job.target_id, "b");
            assert_eq!(executed(&drivers).last().unwrap(), "b");
            let record = runtime.database.job_record(&job.id).await.unwrap().unwrap();
            assert_eq!(text_of(&record, "prompt"), "original");
            assert_eq!(text_of(&record, "session"), "s");
            assert_eq!(
                runtime.database.job_record(&source.id).await.unwrap(),
                before
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"done by a");
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn a_retry_with_a_target_pins_that_target_including_the_same_one() {
        let drivers = outcome_drivers(&[]);
        let harness = two_targets(drivers.clone()).await;
        let source = run_advise(&harness, "x", "s").await;
        assert_eq!(source.target_id, "a");
        let retried = harness
            .runtime
            .submit_from_job(&source.id, &harness.project.id, "a", None, None)
            .await
            .unwrap();
        let job = harness
            .runtime
            .wait_job(&retried.job_id, secs(10))
            .await
            .unwrap();
        assert_eq!(job.target_id, "a");
        assert_eq!(executed(&drivers), ["a", "a"]);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_with_an_unknown_target_lists_the_profile_targets() {
        let harness = two_targets(outcome_drivers(&[])).await;
        let source = run_advise(&harness, "x", "s").await;
        let before = harness
            .runtime
            .database
            .jobs(&harness.project.id)
            .await
            .unwrap()
            .len();
        let error = harness
            .runtime
            .submit_from_job(&source.id, &harness.project.id, "nope", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.to_string().contains("a, b"), "{error}");
        let after = harness
            .runtime
            .database
            .jobs(&harness.project.id)
            .await
            .unwrap()
            .len();
        assert_eq!(after, before);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_pins_the_routed_next_target_before_profile_order() {
        let drivers = outcome_drivers(&["b"]);
        let harness = two_targets(drivers.clone()).await;
        set_sticky(&harness, "s", "advise", "b").await;
        let source = run_advise(&harness, "x", "s").await;
        assert_eq!(source.state, JobState::Failed);
        assert_eq!(source.target_id, "b");
        assert_eq!(source.result.next_target.as_deref(), Some("a"));
        let retried = harness
            .runtime
            .submit_from_job(&source.id, &harness.project.id, "", None, None)
            .await
            .unwrap();
        let job = harness
            .runtime
            .wait_job(&retried.job_id, secs(10))
            .await
            .unwrap();
        assert_eq!(job.target_id, "a");
        assert_eq!(executed(&drivers), ["b", "a"]);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_without_a_following_healthy_target_is_unavailable() {
        let harness = two_targets(outcome_drivers(&["b"])).await;
        set_sticky(&harness, "s", "advise", "b").await;
        let source = run_advise(&harness, "x", "s").await;
        assert_eq!(source.state, JobState::Failed);
        assert_eq!(source.target_id, "b");
        sql(
            &harness,
            "UPDATE jobs SET next_target='' WHERE id=?",
            &source.id,
        )
        .await;
        let error = harness
            .runtime
            .submit_from_job(&source.id, &harness.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert!(error.next_action.contains("a, b"), "{}", error.next_action);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_from_an_active_state_is_invalid_state() {
        let harness = two_targets(outcome_drivers(&[])).await;
        let source = run_advise(&harness, "x", "s").await;
        sql(
            &harness,
            "UPDATE jobs SET state='running' WHERE id=?",
            &source.id,
        )
        .await;
        let error = harness
            .runtime
            .submit_from_job(&source.id, &harness.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidState);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_next_target_is_the_plain_name_of_the_following_healthy_target() {
        let harness = two_targets(outcome_drivers(&["a"])).await;
        let job = run_advise(&harness, "x", "s").await;
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.target_id, "a");
        assert_eq!(
            harness.runtime.live_routing(&job)["retry"]["next_target"],
            "b"
        );
        open_circuit(&harness.runtime.database, &target_of(&harness, "b")).await;
        // The runner decided at finish time, so a later circuit does not change it.
        assert_eq!(
            harness.runtime.live_routing(&job)["retry"]["next_target"],
            "b"
        );
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_result_text_is_written_to_a_file_under_the_state_directory() {
        let harness = two_targets(outcome_drivers(&["b"])).await;
        let succeeded = run_advise(&harness, "x", "s").await;
        let path = harness.runtime.database.result_path(&succeeded.id);
        assert_eq!(
            path,
            harness
                .home
                .join("results")
                .join(format!("{}.md", succeeded.id))
        );
        eventually(|| async {
            std::fs::read_to_string(&path).is_ok_and(|text| text == "done by a")
        })
        .await;

        open_circuit(&harness.runtime.database, &target_of(&harness, "a")).await;
        let failed = run_advise(&harness, "x", "other").await;
        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(
            std::fs::read_to_string(harness.runtime.database.result_path(&failed.id)).unwrap(),
            ""
        );
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn running_is_published_once_after_start_and_before_terminal() {
        let harness = two_targets(outcome_drivers(&[])).await;
        let subscription = harness.runtime.hub.subscribe_all();
        let request = SubmitRequest {
            session: "s".to_owned(),
            ..harness.request("advise", "x")
        };
        let id = harness.runtime.submit(request).await.unwrap().job_id;
        let mut kinds: Vec<String> = Vec::new();
        while !kinds.iter().any(|kind| kind == "terminal") {
            assert!(subscription.wait(Some(secs(5))).await);
            subscription.clear();
            for (job_id, kind) in subscription.drain() {
                if job_id == id {
                    kinds.push(kind);
                }
            }
        }
        let position = |name: &str| kinds.iter().position(|kind| kind == name).unwrap();
        assert_eq!(kinds.iter().filter(|kind| *kind == "running").count(), 1);
        assert!(position("queued") < position("running"));
        assert!(position("running") < position("terminal"));
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn review_of_ignores_an_excluded_sticky_target_and_runs_on_the_next_independent_target() {
        let drivers = outcome_drivers(&[]);
        let harness = two_targets(drivers.clone()).await;
        let runtime = &harness.runtime;
        let request = SubmitRequest {
            session: "worker".to_owned(),
            ..harness.request("worker", "write code")
        };
        let id = runtime.submit(request).await.unwrap().job_id;
        let worker = runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(worker.target_id, "a");

        set_sticky(&harness, "rev", "review", "a").await;
        let request = SubmitRequest {
            session: "rev".to_owned(),
            review_of: vec![worker.id.clone()],
            ..harness.request("review", "review code")
        };
        let id = runtime.submit(request).await.unwrap().job_id;
        let review = runtime.wait_job(&id, secs(10)).await.unwrap();

        assert_eq!(review.state, JobState::Succeeded);
        assert_eq!(review.target_id, "b");
        assert_eq!(executed(&drivers), ["a", "b"]);
        assert_eq!(sticky(&harness, "rev", "review").await, "b");
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_of_a_review_job_reapplies_the_exclusion() {
        let drivers = outcome_drivers(&[]);
        let harness = Harness::build_with(
            vec![
                target_with("a", "codex"),
                target("b"),
                target_with("c", "pi"),
            ],
            drivers.clone(),
            |_| {},
            RuntimeOptions::default(),
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let id = runtime
            .submit(harness.request("worker", "build"))
            .await
            .unwrap()
            .job_id;
        let worker = runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(worker.target_id, "a");
        let request = SubmitRequest {
            review_of: vec![worker.id.clone()],
            ..harness.request("review", "review")
        };
        let id = runtime.submit(request).await.unwrap().job_id;
        let review = runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(review.target_id, "b");

        // A retry without a target advances to the next independent target of the reduced list.
        let retried = runtime
            .submit_from_job(&review.id, &harness.project.id, "", None, None)
            .await
            .unwrap();
        let next = runtime.wait_job(&retried.job_id, secs(10)).await.unwrap();
        assert_eq!(next.state, JobState::Succeeded);
        assert_eq!(next.target_id, "c");
        let plan = plan_of(&harness, &next.id).await;
        assert_eq!(plan["review_of"], json!([worker.id]));
        assert_eq!(plan["excluded_targets"], json!(["a"]));

        // Pinning the excluded target fails with invalid_request.
        let error = runtime
            .submit_from_job(&review.id, &harness.project.id, "a", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.to_string().contains("b, c"), "{error}");
        runtime.shutdown().await;
    }

    async fn plan_of(harness: &Harness, job_id: &str) -> Value {
        let record = harness
            .runtime
            .database
            .job_record(job_id)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(text_of(&record, "plan_json")).unwrap()
    }
}

#[cfg(test)]
mod execution_cases {
    //! The Runtime execution cases. They run the real runtime over closure drivers.

    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use tokio::sync::{Notify, Semaphore};

    use super::test_support::*;
    use super::*;
    use crate::config::TargetConfig;
    use crate::runner::attempts::harness::{ok, target, target_retry, transient};
    use crate::runner::drivers::{DriverOutcome, DriverResult};
    use crate::runner::planning::{
        execution_plan_data, resolve_execution_plan, target_execution_key,
    };
    use crate::runner::submission::SubmitRequest;
    use crate::runner::targets::TargetPool;
    use crate::runner::test_support::{capture_logs, events_named};
    use crate::store::jobs::NewJob;

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    type Hook = Arc<dyn Fn(String, String) -> BoxFuture<'static, ()> + Send + Sync>;

    /// The resource notifier of the tests. It records the job and the stored state at each call.
    #[derive(Default)]
    struct Notices {
        log: Mutex<Vec<(String, String)>>,
        database: Mutex<Option<Arc<Database>>>,
        hook: Mutex<Option<Hook>>,
        fail: AtomicBool,
    }

    impl Notices {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn failing() -> Arc<Self> {
            let notices = Self::default();
            notices.fail.store(true, Ordering::SeqCst);
            Arc::new(notices)
        }

        fn attach(&self, database: Arc<Database>) {
            *locked(&self.database) = Some(database);
        }

        /// Run a closure at each call, after the call is recorded.
        fn gate(
            &self,
            hook: impl Fn(String, String) -> BoxFuture<'static, ()> + Send + Sync + 'static,
        ) {
            *locked(&self.hook) = Some(Arc::new(hook));
        }

        fn ids(&self) -> Vec<String> {
            locked(&self.log).iter().map(|(id, _)| id.clone()).collect()
        }

        fn states_of(&self, job_id: &str) -> Vec<String> {
            locked(&self.log)
                .iter()
                .filter(|(id, _)| id == job_id)
                .map(|(_, state)| state.clone())
                .collect()
        }

        fn count(&self, job_id: &str) -> usize {
            self.states_of(job_id).len()
        }
    }

    impl JobNotifier for Notices {
        fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let database = locked(&self.database).clone();
                let state = match database {
                    Some(database) => database
                        .job(job_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|job| job.state.to_string())
                        .unwrap_or_default(),
                    None => String::new(),
                };
                locked(&self.log).push((job_id.to_owned(), state.clone()));
                let hook = locked(&self.hook).clone();
                if let Some(hook) = hook {
                    hook(job_id.to_owned(), state).await;
                }
                if self.fail.load(Ordering::SeqCst) {
                    Err("subscription unavailable".to_owned())
                } else {
                    Ok(())
                }
            })
        }
    }

    enum Desktop {
        Shown,
        Refused,
        Panics,
    }

    /// The desktop notifier of the tests. It records the job ID, the state, and the project name.
    struct DesktopLog {
        sent: Mutex<Vec<(String, JobState, String)>>,
        mode: Mutex<Desktop>,
    }

    impl DesktopLog {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                sent: Mutex::new(Vec::new()),
                mode: Mutex::new(Desktop::Shown),
            })
        }

        fn set(&self, mode: Desktop) {
            *locked(&self.mode) = mode;
        }

        fn count(&self) -> usize {
            locked(&self.sent).len()
        }

        fn entry(&self, index: usize) -> (String, JobState, String) {
            locked(&self.sent)[index].clone()
        }

        fn clear(&self) {
            locked(&self.sent).clear();
        }
    }

    impl DesktopNotifier for DesktopLog {
        fn send(&self, job: &JobView, project_name: &str) -> bool {
            locked(&self.sent).push((job.id.clone(), job.state, project_name.to_owned()));
            match *locked(&self.mode) {
                Desktop::Shown => true,
                Desktop::Refused => false,
                Desktop::Panics => panic!("notification daemon down"),
            }
        }
    }

    /// A harness with the notifier of the tests.
    async fn build(
        drivers: Arc<dyn Drivers>,
        notices: &Arc<Notices>,
        desktop: Option<Arc<DesktopLog>>,
        tweak: impl FnOnce(&mut Config),
        start: bool,
    ) -> Harness {
        let options = RuntimeOptions {
            notifier: Some(notices.clone()),
            desktop: desktop.map(|log| log as Arc<dyn DesktopNotifier>),
            ..RuntimeOptions::default()
        };
        let harness = Harness::build(drivers, tweak, options, start).await;
        notices.attach(harness.runtime.database.clone());
        harness
    }

    fn enable_desktop(config: &mut Config) {
        config.notifications.enabled = true;
    }

    async fn restart(
        harness: &Harness,
        drivers: Arc<dyn Drivers>,
        notices: Option<&Arc<Notices>>,
    ) -> Arc<Runtime> {
        let options = RuntimeOptions {
            drivers: Some(drivers),
            notifier: notices.map(|notices| notices.clone() as Arc<dyn JobNotifier>),
            ..RuntimeOptions::default()
        };
        Runtime::start_with(
            (*harness.runtime.config).clone(),
            harness.home.clone(),
            options,
        )
        .await
        .unwrap()
    }

    fn stored_state(harness: &Harness, job_id: &str) -> String {
        let connection =
            rusqlite::Connection::open(harness.runtime.config.database_path()).unwrap();
        connection
            .query_row("SELECT state FROM jobs WHERE id=?", [job_id], |row| {
                row.get(0)
            })
            .unwrap()
    }

    async fn extra_project(harness: &Harness, name: &str) -> ProjectView {
        let path = harness.dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        harness
            .runtime
            .resolve_project(&path.to_string_lossy())
            .await
            .unwrap()
    }

    /// Write a queued job row straight to the store, as a previous daemon would have left it.
    async fn stored_job(harness: &Harness, job_id: &str, agent: &str, prompt: &str, fresh: bool) {
        let config = harness.runtime.current();
        let plan = resolve_execution_plan(agent, &config, "balanced").unwrap();
        harness
            .runtime
            .database
            .create_job(NewJob {
                job_id: job_id.to_owned(),
                project_id: harness.project.id.clone(),
                agent: agent.to_owned(),
                profile: "balanced".to_owned(),
                prompt: prompt.to_owned(),
                plan_json: execution_plan_data(&plan).to_string(),
                session: agent.to_owned(),
                fresh,
                ..NewJob::default()
            })
            .await
            .unwrap();
    }

    fn project_name(harness: &Harness) -> String {
        Path::new(&harness.project.root)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    /// Drivers that fail every call with a transient error. It ports RetryDrivers.
    fn retry_drivers() -> Arc<ClosureDrivers> {
        ClosureDrivers::new(|_| Box::pin(async { transient() }))
    }

    // ---- environment and signature ----

    #[tokio::test]
    async fn the_worker_environment_has_the_ask_url_and_a_token_and_no_refract_token() {
        let envs: Arc<Mutex<Vec<BTreeMap<String, String>>>> = Arc::default();
        let sink = envs.clone();
        let drivers = ClosureDrivers::new(move |call| {
            locked(&sink).push(call.request.env.clone());
            Box::pin(async { ok() })
        });
        let harness = Harness::start(drivers).await;
        let id = harness.submit("check scrubbed env").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        let envs = locked(&envs).clone();
        assert_eq!(envs.len(), 1);
        let config = &harness.runtime.config;
        assert_eq!(
            envs[0]["REFRACT_ASK_URL"],
            format!("http://{}:{}/ask", config.host, config.port)
        );
        assert!(!envs[0]["REFRACT_ASK_TOKEN"].is_empty());
        assert!(!envs[0].contains_key("REFRACT_TOKEN"));
        harness.runtime.shutdown().await;
    }

    #[test]
    fn the_submit_request_has_no_commit_message_and_no_depends_on() {
        // The destructuring lists every field. A new field fails to compile until it is listed here.
        let SubmitRequest {
            project_id: _,
            agent: _,
            prompt: _,
            session: _,
            profile: _,
            fresh: _,
            from_job: _,
            target: _,
            after: _,
            review_of: _,
            reasoning: _,
            next_target: _,
            phase: _,
            session_key: _,
            job_id: _,
            copy_fresh: _,
            copy_reasoning: _,
        } = SubmitRequest::new("project", "worker", "prompt");
    }

    #[test]
    fn the_submission_result_has_no_resource_uri() {
        let result = crate::models::SubmissionResult {
            job_id: "job".to_owned(),
            state: JobState::Queued,
        };
        let data = serde_json::to_value(&result).unwrap();
        assert_eq!(data, json!({"job_id": "job", "state": "queued"}));
        assert!(data.get("resource_uri").is_none());
    }

    // ---- capacity ----

    #[tokio::test]
    async fn global_project_and_target_capacities_apply_together() {
        let release = Arc::new(Semaphore::new(0));
        let gate = release.clone();
        let drivers = ClosureDrivers::new(move |_| {
            let gate = gate.clone();
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                ok()
            })
        });
        let harness = Harness::start(drivers.clone()).await;
        let runtime = &harness.runtime;
        assert_eq!(runtime.scheduler.max_jobs, 2);
        let project_b = extra_project(&harness, "project-b").await;
        let project_c = extra_project(&harness, "project-c").await;
        let request = |project: &ProjectView, session: &str| SubmitRequest {
            session: session.to_owned(),
            ..SubmitRequest::new(project.id.clone(), "advise", session)
        };
        let first = runtime
            .submit(request(&harness.project, "first"))
            .await
            .unwrap()
            .job_id;
        drivers.wait_calls(1).await;
        let second = runtime
            .submit(request(&project_b, "second"))
            .await
            .unwrap()
            .job_id;
        eventually(|| async { harness.state(&second).await == JobState::Running }).await;
        assert_eq!(runtime.scheduler.active_jobs(), 2);
        assert_eq!(drivers.call_count(), 1);

        let third = runtime
            .submit(request(&project_c, "third"))
            .await
            .unwrap()
            .job_id;
        let fourth = runtime
            .submit(request(&harness.project, "fourth"))
            .await
            .unwrap()
            .job_id;
        assert_eq!(harness.state(&third).await, JobState::Queued);
        assert_eq!(harness.state(&fourth).await, JobState::Queued);

        release.add_permits(16);
        for id in [&first, &second, &third, &fourth] {
            assert_eq!(harness.finish(id).await, JobState::Succeeded);
        }
        assert_eq!(drivers.peak.load(Ordering::SeqCst), 1);
        runtime.shutdown().await;
    }

    // ---- cancellation ----

    #[tokio::test]
    async fn cancelling_a_running_job_persists_the_terminal_state_with_the_model_and_a_duration() {
        let mut primary = target("primary");
        primary.model = "cancel-model".to_owned();
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::build_with(
            vec![primary],
            drivers.clone(),
            |_| {},
            RuntimeOptions::default(),
            true,
        )
        .await;
        let request = harness.request("advise", "cancel me");
        let id = harness.runtime.submit(request).await.unwrap().job_id;
        drivers.wait_calls(1).await;
        harness.runtime.cancel_job(&id).await.unwrap();
        let job = harness.runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(job.state, JobState::Cancelled);
        assert_eq!(job.result.failure_kind.as_deref(), Some("cancelled"));
        assert_eq!(job.result.model.as_deref(), Some("cancel-model"));
        assert!(job.result.duration_ms.is_some());
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_reserved_unstarted_dispatch_then_retry_uses_a_fresh_event_once() {
        let blocker_release = Arc::new(Semaphore::new(0));
        let retry_release = Arc::new(Semaphore::new(0));
        let (blocker_gate, retry_gate) = (blocker_release.clone(), retry_release.clone());
        let drivers = ClosureDrivers::new(move |call| {
            let (blocker_gate, retry_gate) = (blocker_gate.clone(), retry_gate.clone());
            Box::pin(async move {
                match call.request.prompt.as_str() {
                    "blocker" => blocker_gate.acquire().await.unwrap().forget(),
                    "retry-parent" => retry_gate.acquire().await.unwrap().forget(),
                    _ => {}
                }
                ok()
            })
        });
        let notices = Notices::new();
        let entered = Arc::new(Notify::new());
        let release_notice = Arc::new(Semaphore::new(0));
        let gated = Arc::new(AtomicBool::new(false));
        {
            let (entered, release_notice, gated) =
                (entered.clone(), release_notice.clone(), gated.clone());
            notices.gate(move |_, state| {
                let (entered, release_notice, gated) =
                    (entered.clone(), release_notice.clone(), gated.clone());
                Box::pin(async move {
                    if state == "succeeded" && !gated.swap(true, Ordering::SeqCst) {
                        entered.notify_one();
                        release_notice.acquire().await.unwrap().forget();
                    }
                })
            });
        }
        // One worker: the notice of the blocker holds it, so the parent is reserved and never dispatched.
        let harness = build(
            drivers.clone(),
            &notices,
            None,
            |config| config.max_jobs = 1,
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let blocker = harness.submit("blocker").await;
        drivers.wait_calls(1).await;
        blocker_release.add_permits(1);
        tokio::time::timeout(secs(5), entered.notified())
            .await
            .unwrap();
        let parent = runtime
            .submit(harness.request("review", "retry-parent"))
            .await
            .unwrap()
            .job_id;
        assert_eq!(harness.state(&parent).await, JobState::Queued);
        assert_eq!(runtime.scheduler.active_jobs(), 1);
        assert_eq!(runtime.scheduler.dispatch_started(&parent), Some(false));

        let cancelled = runtime.cancel(&parent).await.unwrap();
        assert_eq!(cancelled.state, JobState::Cancelled);
        assert_eq!(harness.state(&parent).await, JobState::Cancelled);
        assert_eq!(runtime.scheduler.active_jobs(), 0);

        let retried = runtime
            .submit_from_job(&parent, &harness.project.id, "primary", None, None)
            .await
            .unwrap()
            .job_id;
        assert_ne!(retried, parent);
        assert_eq!(harness.state(&parent).await, JobState::Cancelled);
        assert_eq!(harness.state(&retried).await, JobState::Queued);
        assert_eq!(runtime.scheduler.active_jobs(), 1);
        assert_eq!(runtime.scheduler.dispatch_started(&retried), Some(false));

        release_notice.add_permits(1);
        eventually(|| async {
            locked(&drivers.prompts)
                .iter()
                .any(|prompt| prompt == "retry-parent")
        })
        .await;
        assert_eq!(runtime.scheduler.dispatch_started(&retried), Some(true));
        retry_release.add_permits(1);
        assert_eq!(harness.finish(&retried).await, JobState::Succeeded);
        assert_eq!(harness.finish(&blocker).await, JobState::Succeeded);
        let retries = locked(&drivers.prompts)
            .iter()
            .filter(|prompt| *prompt == "retry-parent")
            .count();
        assert_eq!(retries, 1);
        assert_eq!(harness.state(&parent).await, JobState::Cancelled);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn queued_and_running_cancellation() {
        let drivers = ClosureDrivers::blocking();
        let notices = Notices::new();
        let harness = build(
            drivers.clone(),
            &notices,
            None,
            |config| config.max_jobs = 1,
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let first = harness.submit("block").await;
        let second = runtime
            .submit(harness.request("review", "never run"))
            .await
            .unwrap()
            .job_id;
        drivers.wait_calls(1).await;
        assert_eq!(
            runtime.cancel(&second).await.unwrap().state,
            JobState::Cancelled
        );
        assert_eq!(
            runtime.cancel(&first).await.unwrap().state,
            JobState::Running
        );
        assert_eq!(harness.finish(&first).await, JobState::Cancelled);
        assert_eq!(harness.finish(&second).await, JobState::Cancelled);
        eventually(|| async { notices.count(&first) >= 3 && notices.count(&second) >= 2 }).await;
        assert_eq!(notices.count(&first), 3);
        assert_eq!(notices.count(&second), 2);
        assert_eq!(drivers.call_count(), 1);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_interrupts_the_target_capacity_wait() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let runtime = &harness.runtime;
        let other = extra_project(&harness, "second").await;
        let first = harness.submit("block").await;
        drivers.wait_calls(1).await;
        let second = runtime
            .submit(SubmitRequest::new(other.id.clone(), "worker", "wait"))
            .await
            .unwrap()
            .job_id;
        eventually(|| async { harness.state(&second).await == JobState::Running }).await;

        let state = runtime.cancel(&second).await.unwrap().state;
        assert!(matches!(state, JobState::Running | JobState::Cancelled));
        let job = runtime.wait_job(&second, secs(5)).await.unwrap();
        assert_eq!(job.state, JobState::Cancelled);
        assert_eq!(drivers.call_count(), 1);
        runtime.cancel(&first).await.unwrap();
        harness.finish(&first).await;
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_interrupts_the_target_capacity_wait() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let runtime = &harness.runtime;
        let other = extra_project(&harness, "second").await;
        let first = harness.submit("block").await;
        drivers.wait_calls(1).await;
        let second = runtime
            .submit(SubmitRequest::new(other.id.clone(), "worker", "wait"))
            .await
            .unwrap()
            .job_id;
        eventually(|| async { harness.state(&second).await == JobState::Running }).await;

        tokio::time::timeout(secs(5), runtime.shutdown())
            .await
            .unwrap();

        assert_eq!(stored_state(&harness, &first), "interrupted");
        assert_eq!(stored_state(&harness, &second), "interrupted");
        assert_eq!(drivers.call_count(), 1);
    }

    #[tokio::test]
    async fn retry_cancellation_before_the_retry_invocation_releases_the_resources() {
        type Holder = Arc<Mutex<Option<(Arc<Runtime>, String)>>>;
        let holder: Holder = Arc::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let (driver_holder, driver_calls) = (holder.clone(), calls.clone());
        let drivers = ClosureDrivers::new(move |_| {
            driver_calls.fetch_add(1, Ordering::SeqCst);
            let found = locked(&driver_holder).clone();
            Box::pin(async move {
                if let Some((runtime, job_id)) = found {
                    runtime.cancel(&job_id).await.unwrap();
                }
                DriverResult::new(
                    DriverOutcome::Retryable,
                    "",
                    "",
                    "transient error",
                    "rate_limit",
                )
            })
        });
        let primary = target_retry("primary");
        let harness = Harness::build_with(
            vec![primary.clone()],
            drivers.clone(),
            |_| {},
            RuntimeOptions::default(),
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let key = target_execution_key(&primary);
        // A half-open circuit: the next attempt claims the probe of the target.
        let health_key = key.clone();
        runtime
            .database
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES (?, 1, '2000-01-01T00:00:00+00:00', 60, '')",
                    [health_key],
                )
            })
            .await
            .unwrap();
        let id = harness.submit("cancel prompt").await;
        *locked(&holder) = Some((runtime.clone(), id.clone()));
        let job = runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(job.state, JobState::Cancelled);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let health = runtime.database.target_health(&key).await.unwrap();
        assert_eq!(health.probe_job_id, "");
        assert_eq!(runtime.target_executor.pool.target_active("primary"), 0);
        runtime.shutdown().await;
    }

    // ---- notification ----

    #[tokio::test]
    async fn a_retry_is_not_lost_while_the_terminal_notifier_is_paused() {
        let calls = Arc::new(AtomicUsize::new(0));
        let first_gate = Arc::new(Semaphore::new(0));
        let (counter, gate) = (calls.clone(), first_gate.clone());
        let drivers = ClosureDrivers::new(move |_| {
            let number = counter.fetch_add(1, Ordering::SeqCst) + 1;
            let gate = gate.clone();
            Box::pin(async move {
                if number == 1 {
                    gate.acquire().await.unwrap().forget();
                    return DriverResult::new(
                        DriverOutcome::RequestFatal,
                        "",
                        "",
                        "failed",
                        "request_error",
                    );
                }
                DriverResult::new(DriverOutcome::Success, "", "retried", "", "")
            })
        });
        let notices = Notices::new();
        let entered = Arc::new(Notify::new());
        let release_notice = Arc::new(Semaphore::new(0));
        let gated = Arc::new(AtomicBool::new(false));
        {
            let (entered, release_notice, gated) =
                (entered.clone(), release_notice.clone(), gated.clone());
            notices.gate(move |_, state| {
                let (entered, release_notice, gated) =
                    (entered.clone(), release_notice.clone(), gated.clone());
                Box::pin(async move {
                    if state == "failed" && !gated.swap(true, Ordering::SeqCst) {
                        entered.notify_one();
                        release_notice.acquire().await.unwrap().forget();
                    }
                })
            });
        }
        let harness = build(drivers.clone(), &notices, None, |_| {}, true).await;
        let runtime = &harness.runtime;
        let id = harness.submit("retry race").await;
        drivers.wait_calls(1).await;
        first_gate.add_permits(1);
        tokio::time::timeout(secs(5), entered.notified())
            .await
            .unwrap();

        let retried = runtime
            .submit_from_job(&id, &harness.project.id, "primary", None, None)
            .await
            .unwrap()
            .job_id;
        assert!(matches!(
            harness.state(&retried).await,
            JobState::Queued | JobState::Running | JobState::Succeeded
        ));
        release_notice.add_permits(1);
        assert_eq!(harness.finish(&retried).await, JobState::Succeeded);
        assert_eq!(harness.state(&id).await, JobState::Failed);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn job_state_transitions_notify_after_persistence() {
        let notices = Notices::new();
        let harness = build(ClosureDrivers::succeeding(), &notices, None, |_| {}, true).await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        eventually(|| async { notices.count(&id) >= 3 }).await;
        assert_eq!(notices.ids(), [id.clone(), id.clone(), id.clone()]);
        // Each notice reads the stored state, so the last one saw the committed terminal state.
        assert_eq!(
            notices.states_of(&id).last().map(String::as_str),
            Some("succeeded")
        );
        assert!(notices.states_of(&id).iter().all(|state| !state.is_empty()));
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_notification_failure_does_not_change_the_job_outcome() {
        let notices = Notices::failing();
        let harness = build(ClosureDrivers::succeeding(), &notices, None, |_| {}, true).await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        eventually(|| async { notices.count(&id) >= 3 }).await;
        assert_eq!(harness.state(&id).await, JobState::Succeeded);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_transition_notifies_each_job_resource() {
        let notices = Notices::new();
        let harness = build(retry_drivers(), &notices, None, |_| {}, true).await;
        let runtime = &harness.runtime;
        let id = harness.submit("retry").await;
        assert_eq!(harness.finish(&id).await, JobState::Failed);
        let retried = runtime
            .submit_from_job(&id, &harness.project.id, "primary", None, None)
            .await
            .unwrap()
            .job_id;
        assert_eq!(harness.finish(&retried).await, JobState::Failed);
        // run notifies after the terminal signal, so the last notices can arrive after wait returns.
        eventually(|| async { notices.count(&id) >= 3 && notices.count(&retried) >= 3 }).await;
        assert_eq!(notices.count(&id), 3);
        assert_eq!(notices.count(&retried), 3);
        assert_eq!(notices.ids().len(), 6);
        runtime.shutdown().await;
    }

    // ---- restart and recovery ----

    #[tokio::test]
    async fn startup_recovers_interrupted_jobs_before_admission() {
        let drivers = ClosureDrivers::succeeding();
        let harness = Harness::idle(drivers.clone()).await;
        stored_job(&harness, "interrupted-job", "advise", "interrupted", false).await;
        harness
            .runtime
            .database
            .start_job("interrupted-job")
            .await
            .unwrap();
        harness.runtime.start_services().await.unwrap();
        assert_eq!(
            harness.state("interrupted-job").await,
            JobState::Interrupted
        );
        assert_eq!(drivers.call_count(), 0);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn restart_releases_an_orphaned_probe_to_half_open() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let key = target_execution_key(&harness.runtime.current().targets[0]);
        let row_key = key.clone();
        harness
            .runtime
            .database
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES (?, 1, '2000-01-01T00:00:00+00:00', 60, 'dead-job')",
                    [row_key],
                )
            })
            .await
            .unwrap();
        harness.runtime.shutdown().await;

        let restarted = restart(&harness, ClosureDrivers::succeeding(), None).await;
        let health = restarted.database.target_health(&key).await.unwrap();
        assert_eq!(health.probe_job_id, "");
        assert!(!TargetPool::is_circuit_open(
            &health.circuit_open_until,
            crate::runner::now_micros(),
            &health.probe_job_id
        ));
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_leaves_an_unstarted_queued_job_durable_for_the_restart() {
        let drivers = ClosureDrivers::blocking();
        let harness = build(
            drivers.clone(),
            &Notices::new(),
            None,
            |config| config.max_jobs = 1,
            true,
        )
        .await;
        let active = harness.submit("block active").await;
        let queued = harness
            .runtime
            .submit(harness.request("review", "run after restart"))
            .await
            .unwrap()
            .job_id;
        drivers.wait_calls(1).await;

        harness.runtime.shutdown().await;
        assert_eq!(stored_state(&harness, &active), "interrupted");
        assert_eq!(stored_state(&harness, &queued), "queued");

        let restarted = restart(&harness, ClosureDrivers::succeeding(), None).await;
        let job = restarted.wait_job(&queued, secs(10)).await.unwrap();
        assert_eq!(job.state, JobState::Succeeded);
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_interrupts_an_active_job() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let id = harness.submit("block").await;
        drivers.wait_calls(1).await;
        harness.runtime.shutdown().await;
        assert_eq!(stored_state(&harness, &id), "interrupted");
        assert_eq!(drivers.running.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn startup_interrupts_a_persisted_running_job_without_reset() {
        let notices = Notices::new();
        let harness = build(ClosureDrivers::succeeding(), &notices, None, |_| {}, false).await;
        stored_job(&harness, "running", "worker", "change", false).await;
        harness.runtime.database.start_job("running").await.unwrap();
        let partial = harness.dir.path().join("repo").join("partial.txt");
        std::fs::write(&partial, "partial\n").unwrap();

        harness.runtime.start_services().await.unwrap();

        assert_eq!(harness.state("running").await, JobState::Interrupted);
        assert_eq!(notices.ids(), ["running"]);
        assert_eq!(std::fs::read_to_string(&partial).unwrap(), "partial\n");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_fresh_flag_survives_a_daemon_restart() {
        let sessions: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = sessions.clone();
        let drivers = ClosureDrivers::new(move |call| {
            locked(&sink).push(call.request.session_id.clone());
            Box::pin(async {
                DriverResult::new(DriverOutcome::Success, "restarted-session", "done", "", "")
            })
        });
        let harness = Harness::idle(drivers.clone()).await;
        let key = target_execution_key(&harness.runtime.current().targets[0]);
        harness
            .runtime
            .database
            .store_session(&harness.project.id, "worker", "worker", &key, "old-session")
            .await
            .unwrap();
        stored_job(
            &harness,
            "queued-fresh",
            "worker",
            "fresh restart prompt",
            true,
        )
        .await;

        harness.runtime.start_services().await.unwrap();

        assert_eq!(harness.finish("queued-fresh").await, JobState::Succeeded);
        assert_eq!(*locked(&sessions), [""]);
        assert_eq!(*locked(&drivers.prompts), ["fresh restart prompt"]);
        harness.runtime.shutdown().await;
    }

    // ---- registration ----

    #[tokio::test]
    async fn registration_accepts_a_plain_directory() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let project = extra_project(&harness, "plain-project").await;
        assert!(project.root.ends_with("plain-project"), "{}", project.root);
        assert!(!project.root.contains('\\'), "{}", project.root);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn registration_rejects_missing_or_file_paths() {
        for kind in ["missing", "file"] {
            let harness = Harness::idle(ClosureDrivers::succeeding()).await;
            let path = harness.dir.path().join("project");
            if kind == "file" {
                std::fs::write(&path, "not a directory\n").unwrap();
            }
            let error = harness
                .runtime
                .resolve_project(&path.to_string_lossy())
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidPath, "{kind}");
            harness.runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn a_job_in_a_plain_directory_succeeds() {
        // The Python test also intercepts every Git spawn. A Rust test cannot intercept a spawn without a
        // process-wide PATH change, so this case checks the outcome only.
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let project = extra_project(&harness, "plain-project").await;
        let id = harness
            .runtime
            .submit(SubmitRequest::new(project.id.clone(), "advise", "inspect"))
            .await
            .unwrap()
            .job_id;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        harness.runtime.shutdown().await;
    }

    // ---- desktop notifications ----

    #[tokio::test]
    async fn terminal_desktop_notifications_for_succeeded_and_failed_jobs() {
        let desktop = DesktopLog::new();
        let drivers = ClosureDrivers::new(|call| {
            Box::pin(async move {
                if call.request.prompt == "fail" {
                    return crate::runner::attempts::harness::fatal();
                }
                ok()
            })
        });
        let harness = build(
            drivers,
            &Notices::new(),
            Some(desktop.clone()),
            enable_desktop,
            true,
        )
        .await;
        let name = project_name(&harness);
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        eventually(|| async { desktop.count() == 1 }).await;
        assert_eq!(
            desktop.entry(0),
            (id.clone(), JobState::Succeeded, name.clone())
        );

        desktop.clear();
        let failing = harness.submit("fail").await;
        assert_eq!(harness.finish(&failing).await, JobState::Failed);
        eventually(|| async { desktop.count() == 1 }).await;
        assert_eq!(desktop.entry(0), (failing, JobState::Failed, name));
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_desktop_notifications_for_a_queued_cancel_and_a_startup_recovery() {
        let desktop = DesktopLog::new();
        let drivers = ClosureDrivers::blocking();
        let harness = build(
            drivers.clone(),
            &Notices::new(),
            Some(desktop.clone()),
            |config| {
                config.max_jobs = 1;
                enable_desktop(config);
            },
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let name = project_name(&harness);
        let first = harness.submit("block").await;
        let second = runtime
            .submit(harness.request("review", "never run"))
            .await
            .unwrap()
            .job_id;
        drivers.wait_calls(1).await;
        assert_eq!(
            runtime.cancel(&second).await.unwrap().state,
            JobState::Cancelled
        );
        assert_eq!(harness.finish(&second).await, JobState::Cancelled);
        eventually(|| async { desktop.count() == 1 }).await;
        assert_eq!(
            desktop.entry(0),
            (second, JobState::Cancelled, name.clone())
        );
        runtime.cancel(&first).await.unwrap();
        harness.finish(&first).await;
        runtime.shutdown().await;

        let recovery_desktop = DesktopLog::new();
        let recovery = build(
            ClosureDrivers::succeeding(),
            &Notices::new(),
            Some(recovery_desktop.clone()),
            enable_desktop,
            false,
        )
        .await;
        stored_job(&recovery, "interrupted-job", "worker", "interrupted", false).await;
        recovery
            .runtime
            .database
            .start_job("interrupted-job")
            .await
            .unwrap();
        recovery.runtime.start_services().await.unwrap();
        assert_eq!(
            recovery.state("interrupted-job").await,
            JobState::Interrupted
        );
        eventually(|| async { recovery_desktop.count() == 1 }).await;
        assert_eq!(
            recovery_desktop.entry(0),
            ("interrupted-job".to_owned(), JobState::Interrupted, name)
        );
        recovery.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_desktop_notifications_are_disabled_by_default() {
        let desktop = DesktopLog::new();
        let notices = Notices::new();
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            |_| {},
            true,
        )
        .await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        // The third resource notice ends the terminal notification, so a desktop call would have happened.
        eventually(|| async { notices.count(&id) >= 3 }).await;
        assert_eq!(desktop.count(), 0);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn no_desktop_notification_for_a_queued_running_or_retried_job_until_it_ends() {
        let desktop = DesktopLog::new();
        let harness = build(
            retry_drivers(),
            &Notices::new(),
            Some(desktop.clone()),
            enable_desktop,
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let id = harness.submit("retry").await;
        assert_eq!(harness.finish(&id).await, JobState::Failed);
        eventually(|| async { desktop.count() == 1 }).await;

        let retried = runtime
            .submit_from_job(&id, &harness.project.id, "primary", None, None)
            .await
            .unwrap()
            .job_id;
        assert_ne!(retried, id);
        assert_eq!(desktop.count(), 1);
        assert_eq!(harness.finish(&retried).await, JobState::Failed);
        eventually(|| async { desktop.count() == 2 }).await;
        assert_eq!(desktop.entry(1).0, retried);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_desktop_notification_failure_is_isolated_and_logged_once() {
        let (_guard, events) = capture_logs();
        let desktop = DesktopLog::new();
        desktop.set(Desktop::Refused);
        let notices = Notices::new();
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            enable_desktop,
            true,
        )
        .await;
        let first = harness.submit("inspect").await;
        assert_eq!(harness.finish(&first).await, JobState::Succeeded);
        eventually(|| async { notices.count(&first) >= 3 }).await;
        eventually(|| async {
            !events_named(&events, "job.desktop_notification_failed").is_empty()
        })
        .await;
        let failed = events_named(&events, "job.desktop_notification_failed");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].field("job_id"), first);

        // A notifier that panics is isolated in the same way.
        desktop.set(Desktop::Panics);
        events.lock().unwrap().clear();
        let second = harness.submit("inspect2").await;
        assert_eq!(harness.finish(&second).await, JobState::Succeeded);
        eventually(|| async { notices.count(&second) >= 3 }).await;
        eventually(|| async {
            !events_named(&events, "job.desktop_notification_failed").is_empty()
        })
        .await;
        let failed = events_named(&events, "job.desktop_notification_failed");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].field("job_id"), second);
        assert_eq!(notices.states_of(&second).len(), 3);
        harness.runtime.shutdown().await;
    }

    fn set_notifications(runtime: &Runtime, enabled: bool) {
        let mut catalogs = locked(&runtime.catalogs);
        let mut config = (*catalogs.current).clone();
        config.notifications.enabled = enabled;
        catalogs.current = Arc::new(config);
    }

    #[tokio::test]
    async fn terminal_desktop_notifications_follow_the_live_catalog() {
        let desktop = DesktopLog::new();
        let notices = Notices::new();
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            |_| {},
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let first = harness.submit("inspect1").await;
        harness.finish(&first).await;
        eventually(|| async { notices.count(&first) >= 3 }).await;
        assert_eq!(desktop.count(), 0);

        set_notifications(runtime, true);
        let second = harness.submit("inspect2").await;
        harness.finish(&second).await;
        eventually(|| async { desktop.count() == 1 }).await;

        set_notifications(runtime, false);
        let third = harness.submit("inspect3").await;
        harness.finish(&third).await;
        eventually(|| async { notices.count(&third) >= 3 }).await;
        assert_eq!(desktop.count(), 1);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_concurrent_retry_preserves_the_terminal_notification() {
        let desktop = DesktopLog::new();
        let notices = Notices::new();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        {
            let (entered, release, paused) = (entered.clone(), release.clone(), paused.clone());
            notices.gate(move |_, _| {
                let (entered, release, paused) = (entered.clone(), release.clone(), paused.clone());
                Box::pin(async move {
                    if !paused.swap(true, Ordering::SeqCst) {
                        entered.notify_one();
                        release.acquire().await.unwrap().forget();
                    }
                })
            });
        }
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            enable_desktop,
            false,
        )
        .await;
        let runtime = &harness.runtime;
        stored_job(&harness, "failed-1", "worker", "fail", false).await;
        runtime
            .database
            .finish_job(
                "failed-1",
                "failed",
                crate::store::jobs::FinishJob {
                    target: "primary".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let publisher = runtime.clone();
        let publish = tokio::spawn(async move { publisher.notify_job("failed-1").await });
        tokio::time::timeout(secs(5), entered.notified())
            .await
            .unwrap();

        let retried = runtime
            .submit_from_job("failed-1", &harness.project.id, "primary", None, None)
            .await
            .unwrap();
        assert_eq!(retried.state, JobState::Queued);
        assert_eq!(harness.state("failed-1").await, JobState::Failed);

        release.add_permits(1);
        publish.await.unwrap();
        eventually(|| async { desktop.count() >= 1 }).await;
        assert_eq!(
            desktop.entry(0),
            (
                "failed-1".to_owned(),
                JobState::Failed,
                project_name(&harness)
            )
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_snapshot_lookup_failure_gives_a_warning_and_still_notifies_the_resource() {
        let (_guard, events) = capture_logs();
        let notices = Notices::new();
        let desktop = DesktopLog::new();
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            enable_desktop,
            false,
        )
        .await;
        // A closed store fails every lookup.
        harness.runtime.database.close();

        harness.runtime.notify_job("job-snapshot-err").await;

        assert_eq!(notices.ids(), ["job-snapshot-err"]);
        let failed = events_named(&events, "job.desktop_notification_failed");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].field("job_id"), "job-snapshot-err");
        assert!(!failed[0].field("error").is_empty());
        assert_eq!(desktop.count(), 0);
    }

    #[tokio::test]
    async fn a_disabled_desktop_notification_does_not_look_the_job_up() {
        let (_guard, events) = capture_logs();
        let notices = Notices::new();
        let desktop = DesktopLog::new();
        let harness = build(
            ClosureDrivers::succeeding(),
            &notices,
            Some(desktop.clone()),
            |_| {},
            false,
        )
        .await;
        // A lookup on the closed store would log a failure.
        harness.runtime.database.close();

        harness.runtime.notify_job("job-disabled").await;

        assert_eq!(notices.ids(), ["job-disabled"]);
        assert!(events_named(&events, "job.desktop_notification_failed").is_empty());
        assert_eq!(desktop.count(), 0);
    }

    // ---- catalog and stream ----

    fn stream_events(rows: Vec<crate::store::Row>) -> Vec<Value> {
        rows.into_iter().map(Value::Object).collect()
    }

    async fn plan_json(runtime: &Runtime, job_id: &str) -> Value {
        let record = runtime.database.job_record(job_id).await.unwrap().unwrap();
        serde_json::from_str(text_of(&record, "plan_json")).unwrap()
    }

    #[tokio::test]
    async fn new_submissions_use_the_refreshed_catalog_while_an_existing_plan_stays_stable() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repository = dir.path().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&repository).unwrap();
        let path = home.join("config.toml");
        let source = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\nmodel = \"old-model\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n";
        std::fs::write(&path, source).unwrap();
        let config = crate::config::load_config_at(&path, &home).unwrap();
        let options = RuntimeOptions {
            drivers: Some(ClosureDrivers::succeeding()),
            ..RuntimeOptions::default()
        };
        let runtime = Runtime::build(config, home.clone(), options).unwrap();
        runtime.start_services().await.unwrap();
        let project = runtime
            .resolve_project(&repository.to_string_lossy())
            .await
            .unwrap();
        let first = runtime
            .submit(SubmitRequest::new(
                project.id.clone(),
                "worker",
                "first task",
            ))
            .await
            .unwrap()
            .job_id;
        let before = plan_json(&runtime, &first).await;
        assert_eq!(before["targets"][0]["model"], "old-model");

        std::fs::write(&path, source.replace("old-model", "new-model")).unwrap();
        runtime.publish_configuration().unwrap();
        assert_eq!(runtime.current().targets[0].model, "new-model");

        let second = runtime
            .submit(SubmitRequest::new(
                project.id.clone(),
                "worker",
                "second task",
            ))
            .await
            .unwrap()
            .job_id;
        assert_eq!(
            plan_json(&runtime, &second).await["targets"][0]["model"],
            "new-model"
        );
        assert_eq!(
            plan_json(&runtime, &first).await["targets"][0]["model"],
            "old-model"
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_attempt_finished_event_has_the_cancelled_status_on_job_cancellation() {
        let drivers = ClosureDrivers::new(|call| {
            Box::pin(async move {
                if let Some(on_event) = &call.hooks.on_event {
                    on_event(json!({"kind": "assistant.text.delta", "entity_id": "msg-1", "data": {"text": "stream before cancel"}})).await;
                }
                call.hooks.cancel.cancelled().await;
                DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled")
            })
        });
        let harness = Harness::start(drivers.clone()).await;
        let id = harness.submit("cancel test").await;
        drivers.wait_calls(1).await;
        harness.runtime.cancel(&id).await.unwrap();
        assert_eq!(harness.finish(&id).await, JobState::Cancelled);

        let database = harness.runtime.database.clone();
        let read = || async { stream_events(database.read_stream(&id, 0, 1000).await.unwrap().0) };
        eventually(|| async {
            read()
                .await
                .iter()
                .any(|event| event["kind"] == "attempt.finished")
        })
        .await;
        let events = read().await;
        assert!(
            events
                .iter()
                .any(|event| event["kind"] == "assistant.text.delta")
        );
        let finished: Vec<&Value> = events
            .iter()
            .filter(|event| event["kind"] == "attempt.finished")
            .collect();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["attempt"], 1);
        assert_eq!(finished[0]["data"]["status"], "cancelled");
        assert_eq!(finished[0]["data"]["outcome"], "CANCELLED");
        assert_eq!(finished[0]["data"]["error_code"], "cancelled");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_single_failed_execution_keeps_its_transcript_and_metadata_across_a_reload() {
        let drivers = ClosureDrivers::new(|call| {
            Box::pin(async move {
                if let Some(on_event) = &call.hooks.on_event {
                    on_event(json!({"kind": "assistant.text.delta", "entity_id": "msg-1", "data": {"text": "attempt-1-text"}})).await;
                }
                DriverResult::new(
                    DriverOutcome::Retryable,
                    "",
                    "",
                    "transient error",
                    "network_err",
                )
            })
        });
        let harness = Harness::start(drivers).await;
        let id = harness.submit("retry test").await;
        let job = harness.runtime.wait_job(&id, secs(10)).await.unwrap();
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.result.failure_kind.as_deref(), Some("transient"));
        harness.runtime.shutdown().await;

        let reloaded = restart(&harness, ClosureDrivers::succeeding(), None).await;
        let events = stream_events(reloaded.database.read_stream(&id, 0, 1000).await.unwrap().0);
        let deltas: Vec<&Value> = events
            .iter()
            .filter(|event| event["attempt"] == 1 && event["kind"] == "assistant.text.delta")
            .collect();
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0]["data"]["text"], "attempt-1-text");
        let stored = reloaded.database.job(&id).await.unwrap().unwrap();
        assert_eq!(stored.result.failure_kind.as_deref(), Some("transient"));
        reloaded.shutdown().await;
    }

    const SINGLE: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n";
    const TWO: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"a\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"b\"\nbackend = \"claude\"\n\n[profiles.balanced]\nadvise = [\"a\", \"b\"]\nreview = [\"a\", \"b\"]\n\n[profiles.alternate]\nadvise = [\"a\", \"b\"]\nreview = [\"a\", \"b\"]\n";
    const ROUND_ROBIN: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"a\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"b\"\nbackend = \"claude\"\n\n[profiles.balanced]\nadvise = { targets = [\"a\", \"b\"], strategy = \"round-robin\" }\n";

    struct FileRuntime {
        runtime: Arc<Runtime>,
        _dir: tempfile::TempDir,
        path: PathBuf,
        root: PathBuf,
        project: ProjectView,
    }

    impl FileRuntime {
        async fn new(source: &str, start: bool, drivers: Arc<dyn Drivers>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let root = dir.path().join("project");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&root).unwrap();
            let path = home.join("config.toml");
            std::fs::write(&path, source).unwrap();
            let config = crate::config::load_config_at(&path, &home).unwrap();
            let options = RuntimeOptions {
                drivers: Some(drivers),
                ..RuntimeOptions::default()
            };
            let runtime = Runtime::build(config, home, options).unwrap();
            if start {
                runtime.start_services().await.unwrap();
            }
            let project = runtime
                .resolve_project(&root.to_string_lossy())
                .await
                .unwrap();
            Self {
                runtime,
                _dir: dir,
                path,
                root,
                project,
            }
        }

        async fn idle(source: &str) -> Self {
            Self::new(source, false, ClosureDrivers::succeeding()).await
        }

        fn rewrite(&self, change: impl FnOnce(String) -> String) {
            let text = std::fs::read_to_string(&self.path).unwrap();
            std::fs::write(&self.path, change(text)).unwrap();
        }

        fn revision(&self) -> String {
            use sha2::{Digest, Sha256};
            Sha256::digest(std::fs::read(&self.path).unwrap())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }

        async fn submit(&self, agent: &str, prompt: &str) -> Result<Submission, ApiError> {
            self.runtime
                .submit(SubmitRequest::new(self.project.id.clone(), agent, prompt))
                .await
        }

        /// A stored job of the agent, as a previous daemon left it.
        async fn create(&self, job_id: &str, agent: &str) {
            create_job_for(
                &self.runtime,
                &self.project.id,
                job_id,
                agent,
                "x",
                job_id,
                false,
            )
            .await;
        }

        async fn fail(&self, job_id: &str, kind: Option<&str>, next_target: &str) {
            self.runtime
                .database
                .finish_job(
                    job_id,
                    "failed",
                    crate::store::jobs::FinishJob {
                        target: "a".to_owned(),
                        failure_kind: kind.map(str::to_owned),
                        next_target: next_target.to_owned(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }

        async fn plan_targets(&self, agent: &str) -> Vec<TargetConfig> {
            resolve_execution_plan(agent, &self.runtime.current(), "balanced")
                .unwrap()
                .targets
        }

        async fn job_count(&self) -> usize {
            self.runtime
                .database
                .jobs(&self.project.id)
                .await
                .unwrap()
                .len()
        }

        async fn health_row(
            &self,
            target: &TargetConfig,
            circuit_open_until: &'static str,
            cooldown_s: i64,
            probe: &'static str,
        ) {
            let key = target_execution_key(target);
            self.runtime
                .database
                .write(move |tx| {
                    tx.execute(
                        "INSERT OR REPLACE INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES (?, 1, ?, ?, ?)",
                        rusqlite::params![key, circuit_open_until, cooldown_s, probe],
                    )
                })
                .await
                .unwrap();
        }
    }

    async fn create_job_for(
        runtime: &Runtime,
        project_id: &str,
        job_id: &str,
        agent: &str,
        prompt: &str,
        session: &str,
        fresh: bool,
    ) {
        let config = runtime.current();
        let plan = resolve_execution_plan(agent, &config, "balanced").unwrap();
        runtime
            .database
            .create_job(NewJob {
                job_id: job_id.to_owned(),
                project_id: project_id.to_owned(),
                agent: agent.to_owned(),
                profile: "balanced".to_owned(),
                prompt: prompt.to_owned(),
                plan_json: execution_plan_data(&plan).to_string(),
                session: session.to_owned(),
                fresh,
                ..NewJob::default()
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_retry_pins_the_target_and_submit_prechecks_every_open_target() {
        let source = TWO.replace(
            "default_profile = \"balanced\"\n",
            "default_profile = \"balanced\"\nbreaker_base_cooldown_s = 7\n",
        );
        let fr = FileRuntime::idle(&source).await;
        let runtime = &fr.runtime;
        let first = fr.submit("advise", "hello").await.unwrap().job_id;
        runtime
            .database
            .finish_job(
                &first,
                "failed",
                crate::store::jobs::FinishJob {
                    target: "a".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let retried = runtime
            .submit_from_job(&first, &fr.project.id, "b", None, None)
            .await
            .unwrap();
        let stored = plan_json(runtime, &retried.job_id).await;
        assert_eq!(stored["selection"]["targets"], json!(["b"]));
        assert!(stored.get("environment_targets").is_none());
        assert_eq!(fr.job_count().await, 2);

        for target in fr.plan_targets("advise").await {
            runtime
                .database
                .record_target_failure(
                    &target_execution_key(&target),
                    "2999-01-01T00:00:00+00:00",
                    crate::store::health::FailureOptions {
                        immediate: true,
                        base_cooldown_s: 7,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        let error = fr.submit("advise", "no row").await.unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert!(error.retry_after_s.is_some());
        assert_eq!(fr.job_count().await, 2);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_context_overflow_job_reports_the_runners_next_target() {
        let fr = FileRuntime::idle(TWO).await;
        fr.create("overflow-route", "advise").await;
        fr.fail("overflow-route", Some("context_overflow"), "b")
            .await;
        let view = fr
            .runtime
            .database
            .job("overflow-route")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fr.runtime.live_routing(&view)["retry"]["next_target"], "b");
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_reported_next_target_is_the_persisted_decision_whatever_the_circuits_do_later() {
        let fr = FileRuntime::idle(TWO).await;
        let targets = fr.plan_targets("advise").await;
        for open in [false, true] {
            let id = if open {
                "live-route-open"
            } else {
                "live-route-closed"
            };
            fr.create(id, "advise").await;
            fr.fail(id, Some("transient"), "b").await;
            if open {
                fr.health_row(&targets[1], "2999-01-01T00:00:00+00:00", 60, "")
                    .await;
            } else {
                fr.runtime
                    .database
                    .record_target_success(&target_execution_key(&targets[1]), 60, None)
                    .await
                    .unwrap();
            }
            let view = fr.runtime.database.job(id).await.unwrap().unwrap();
            assert_eq!(fr.runtime.live_routing(&view)["retry"]["next_target"], "b");
        }
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn live_routing_reports_the_success_the_overflow_and_the_persisted_decision() {
        let fr = FileRuntime::idle(TWO).await;
        let runtime = &fr.runtime;
        fr.create("j1", "advise").await;
        runtime
            .database
            .finish_job(
                "j1",
                "succeeded",
                crate::store::jobs::FinishJob {
                    target: "a".to_owned(),
                    model: "m1".to_owned(),
                    duration_ms: Some(10),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        fr.create("j2", "advise").await;
        fr.fail("j2", Some("context_overflow"), "").await;
        fr.create("j3", "advise").await;
        fr.fail("j3", Some("request_fatal"), "b").await;
        let view = |id: &'static str| async move {
            runtime.live_routing(&runtime.database.job(id).await.unwrap().unwrap())
        };
        let success = view("j1").await;
        assert_eq!(
            success,
            json!({"failure_kind": null, "retry": {"next_target": null}})
        );
        let overflow = view("j2").await;
        assert_eq!(
            overflow,
            json!({"failure_kind": "context_overflow", "retry": {"next_target": null}})
        );
        assert_eq!(view("j3").await["retry"], json!({"next_target": "b"}));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_with_every_target_open_leaves_the_failed_job_untouched() {
        let fr = FileRuntime::idle(TWO).await;
        let runtime = &fr.runtime;
        fr.create("retry-open", "advise").await;
        runtime
            .database
            .record_job_target("retry-open", "a")
            .await
            .unwrap();
        fr.fail("retry-open", Some("transient"), "").await;
        for target in fr.plan_targets("advise").await {
            fr.health_row(&target, "2999-01-01T00:00:00+00:00", 60, "")
                .await;
        }
        let before = runtime.database.job_record("retry-open").await.unwrap();
        let error = runtime
            .submit_from_job("retry-open", &fr.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert!(error.retry_after_s.is_some());
        let after = runtime.database.job_record("retry-open").await.unwrap();
        assert_eq!(after, before);
        assert_eq!(harness_state(&after), "failed");
        runtime.shutdown().await;
    }

    fn harness_state(record: &Option<crate::store::Row>) -> String {
        text_of(record.as_ref().unwrap(), "state").to_owned()
    }

    #[tokio::test]
    async fn the_retry_after_of_held_probes_uses_the_reloaded_cooldown() {
        let source = TWO.replace(
            "default_profile = \"balanced\"\n",
            "default_profile = \"balanced\"\nbreaker_base_cooldown_s = 7\n",
        );
        let fr = FileRuntime::idle(&source).await;
        let runtime = &fr.runtime;
        fr.create("retry-reloaded-cooldown", "advise").await;
        runtime
            .database
            .finish_job("retry-reloaded-cooldown", "failed", Default::default())
            .await
            .unwrap();
        fr.rewrite(|text| {
            text.replace(
                "breaker_base_cooldown_s = 7",
                "breaker_base_cooldown_s = 23",
            )
        });
        runtime.publish_configuration().unwrap();
        for target in fr.plan_targets("advise").await {
            fr.health_row(&target, "", 0, "held-probe").await;
        }
        let error = runtime
            .submit_from_job("retry-reloaded-cooldown", &fr.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert_eq!(error.retry_after_s, Some(23));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_reload_keeps_the_catalog_and_the_health_and_blocks_submission() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let original = runtime.current();
        let original_revision = original.config_revision.clone();

        fr.rewrite(|_| "[daemon\ndefault_profile =".to_owned());
        assert!(fr.submit("advise", "question").await.is_err());

        assert!(Arc::ptr_eq(&runtime.current(), &original));
        let health = runtime.config_health();
        assert!(!health.valid);
        assert_eq!(health.last_known_good_revision, original_revision);
        assert_ne!(health.revision, original_revision);
        assert!(fr.submit("advise", "question").await.is_err());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_configuration_error_does_not_expose_a_secret() {
        let fr = FileRuntime::idle(SINGLE).await;
        let secret = "SUPER_SECRET_CONFIGURATION_VALUE";
        fr.rewrite(|text| format!("{}\n[logging]\nlevel = \"{secret}\"\n", text.trim_end()));
        let error = fr.submit("advise", "question").await.unwrap_err();
        assert!(!error.to_string().contains(secret), "{error}");
        assert!(!format!("{error:?}").contains(secret));
        assert!(!fr.runtime.config_health().latest_error.contains(secret));
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn configuration_identifiers_do_not_leak_from_errors() {
        for kind in ["profile", "workflow"] {
            let fr = FileRuntime::idle(SINGLE).await;
            fr.rewrite(|text| {
                if kind == "profile" {
                    format!("{text}[profiles.\"SECRET_PROFILE\"]\nextends = 5\n")
                } else {
                    text.replace("advise = \"primary\"", "SECRET_WORKFLOW = \"primary\"")
                }
            });
            let error = fr.submit("advise", "question").await.unwrap_err();
            assert!(!error.to_string().contains("SECRET_"), "{kind}: {error}");
            assert!(
                !fr.runtime.config_health().latest_error.contains("SECRET_"),
                "{kind}"
            );
            fr.runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn the_initial_health_is_seeded_from_the_file() {
        let fr = FileRuntime::idle(SINGLE).await;
        let health = fr.runtime.config_health();
        assert!(health.valid);
        assert_eq!(health.revision, fr.revision());
        assert_eq!(health.last_known_good_revision, health.revision);
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn publish_configuration_refreshes_the_catalog_and_the_executor() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let previous = runtime.current();
        fr.rewrite(|text| format!("{text}\n# refreshed\n"));
        runtime.publish_configuration().unwrap();
        let current = runtime.current();
        assert!(!Arc::ptr_eq(&current, &previous));
        // The executor holds a copy of the published catalog, so the check is by revision and by value.
        let executor_config = runtime.target_executor.pool.config();
        assert_eq!(executor_config.config_revision, current.config_revision);
        assert_eq!(executor_config.targets, current.targets);
        let health = runtime.config_health();
        assert!(health.valid);
        assert_eq!(health.revision, fr.revision());
        assert_eq!(current.config_revision, fr.revision());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_project_catalog_is_reused_and_invalidated_by_changes() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let project = fr.project.id.clone();
        let first = runtime.catalog_for_project(&project).await.unwrap();
        assert!(Arc::ptr_eq(
            &runtime.catalog_for_project(&project).await.unwrap(),
            &first
        ));
        fr.submit("advise", "cached").await.unwrap();

        fr.rewrite(|text| format!("{text}\n# changed\n"));
        let second = runtime.catalog_for_project(&project).await.unwrap();
        assert!(!Arc::ptr_eq(&second, &first));

        let local = fr.root.join(".refract").join("config.toml");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, "[profiles.balanced]\nextends = \"balanced\"\n").unwrap();
        let third = runtime.catalog_for_project(&project).await.unwrap();
        assert!(!Arc::ptr_eq(&third, &second));
        assert!(Arc::ptr_eq(
            &runtime.catalog_for_project(&project).await.unwrap(),
            &third
        ));
        std::fs::remove_file(&local).unwrap();
        assert!(!Arc::ptr_eq(
            &runtime.catalog_for_project(&project).await.unwrap(),
            &third
        ));

        fr.rewrite(|_| "invalid TOML [".to_owned());
        for _ in 0..2 {
            assert!(runtime.catalog_for_project(&project).await.is_err());
        }
        assert!(!runtime.config_health().valid);
        fr.rewrite(|_| SINGLE.to_owned());
        assert!(runtime.catalog_for_project(&project).await.is_ok());
        assert!(runtime.config_health().valid);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_project_override_is_active_at_once_and_a_stored_plan_stays_the_same() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let first = fr
            .submit("advise", "initial question")
            .await
            .unwrap()
            .job_id;
        let before = runtime.database.job_record(&first).await.unwrap().unwrap();
        let plan_before = text_of(&before, "plan_json").to_owned();

        let local = fr.root.join(".refract").join("config.toml");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(
            &local,
            "[profiles.balanced]\nextends = \"balanced\"\nadvise = { targets = [\"primary\"], timeout_s = 99 }\n",
        )
        .unwrap();

        let catalog = runtime.catalog_for_project(&fr.project.id).await.unwrap();
        assert_eq!(catalog.profiles["balanced"]["advise"].timeout_s, 99);
        let second = fr
            .submit("advise", "follow-up question")
            .await
            .unwrap()
            .job_id;
        assert!(runtime.database.job(&second).await.unwrap().is_some());
        let after = runtime.database.job_record(&first).await.unwrap().unwrap();
        assert_eq!(text_of(&after, "plan_json"), plan_before);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn start_prunes_expired_terminal_transcripts_and_keeps_active_and_recent_ones() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let day = chrono_free_iso;
        for (id, state, age_days) in [
            ("job-expired-term", "succeeded", 10),
            ("job-recent-term", "succeeded", 2),
            ("job-old-running", "running", 10),
        ] {
            runtime
                .database
                .create_job(NewJob {
                    job_id: id.to_owned(),
                    project_id: fr.project.id.clone(),
                    agent: "advise".to_owned(),
                    profile: "balanced".to_owned(),
                    prompt: "p".to_owned(),
                    plan_json: "{}".to_owned(),
                    session: id.to_owned(),
                    ..NewJob::default()
                })
                .await
                .unwrap();
            let (state, stamp, job) = (state.to_owned(), day(age_days), id.to_owned());
            runtime
                .database
                .write(move |tx| {
                    tx.execute(
                        "UPDATE jobs SET state=?, updated_at=? WHERE id=?",
                        rusqlite::params![state, stamp, job],
                    )
                })
                .await
                .unwrap();
            runtime
                .database
                .append_stream(
                    id,
                    vec![json!({"kind": "assistant.text.delta", "entity_id": "msg-1", "data": {"text": "transcript"}})],
                )
                .await
                .unwrap();
            assert!(runtime.database.stream_path(id).exists());
        }

        runtime.start_services().await.unwrap();

        let expired = runtime
            .database
            .job_record("job-expired-term")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expired["content_pruned"], json!(1));
        assert!(expired["prompt"].is_null());
        assert!(!runtime.database.stream_path("job-expired-term").exists());
        assert!(runtime.database.stream_path("job-recent-term").exists());
        assert!(runtime.database.stream_path("job-old-running").exists());
        let recent = runtime
            .database
            .job_record("job-recent-term")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recent["content_pruned"], json!(0));
        runtime.shutdown().await;
    }

    /// An ISO timestamp of the given number of days ago.
    fn chrono_free_iso(age_days: u64) -> String {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - age_days * 86_400;
        crate::config::inspection::iso_utc(seconds as i64, 0)
    }

    const THREE: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"a\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"b\"\nbackend = \"claude\"\n\n[[targets]]\nid = \"c\"\nbackend = \"pi\"\n\n[profiles.balanced]\nreview = [\"a\", \"b\", \"c\"]\nworker = [\"a\", \"b\", \"c\"]\n";
    const RELOADED: &str = "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"d\"\nbackend = \"agy\"\nmodel = \"example\"\n\n[[targets]]\nid = \"b\"\nbackend = \"codex\"\n\n[[targets]]\nid = \"c\"\nbackend = \"pi\"\n\n[profiles.balanced]\nreview = [\"d\", \"b\", \"c\"]\nworker = [\"d\", \"b\", \"c\"]\n";

    #[tokio::test]
    async fn a_retry_of_a_review_job_restarts_the_reduced_list_after_a_reload_excludes_its_target()
    {
        let fr = FileRuntime::new(THREE, true, ClosureDrivers::succeeding()).await;
        let runtime = &fr.runtime;
        let worker_id = fr.submit("worker", "build").await.unwrap().job_id;
        let worker = runtime
            .wait_job(&worker_id, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(worker.target_id, "a");
        let request = SubmitRequest {
            review_of: vec![worker.id.clone()],
            ..SubmitRequest::new(fr.project.id.clone(), "review", "review")
        };
        let review_id = runtime.submit(request).await.unwrap().job_id;
        let review = runtime
            .wait_job(&review_id, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(review.target_id, "b");

        // The reload replaces target a by d, so the source target b is the excluded one of the new list.
        fr.rewrite(|_| RELOADED.to_owned());
        runtime.publish_configuration().unwrap();
        let retried = runtime
            .submit_from_job(&review.id, &fr.project.id, "", None, None)
            .await
            .unwrap();
        let restarted = runtime
            .wait_job(&retried.job_id, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(restarted.state, JobState::Succeeded);
        assert_eq!(restarted.target_id, "d");
        let record = runtime
            .database
            .job_record(&restarted.id)
            .await
            .unwrap()
            .unwrap();
        let plan: Value = serde_json::from_str(text_of(&record, "plan_json")).unwrap();
        assert_eq!(plan["review_of"], json!([worker.id]));
        assert_eq!(plan["excluded_targets"], json!(["b"]));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_only_configuration_change_keeps_the_existing_sessions() {
        let fr = FileRuntime::idle(SINGLE).await;
        let runtime = &fr.runtime;
        let initial = target_execution_key(&runtime.current().targets[0]);
        runtime
            .database
            .store_session(
                &fr.project.id,
                "ctx_1",
                "worker",
                &initial,
                "sess_historical_123",
            )
            .await
            .unwrap();
        fr.rewrite(|text| {
            text.replace(
                "backend = \"codex\"\n",
                "backend = \"codex\"\nretry = { attempts = 2, codes = [\"service_error\"] }\n",
            )
        });
        runtime.publish_configuration().unwrap();
        let reconfigured = runtime.current().targets[0].clone();
        assert_eq!(reconfigured.retry.attempts, 2);
        let key = target_execution_key(&reconfigured);
        assert_eq!(key, initial);
        assert_eq!(
            runtime
                .database
                .session(&fr.project.id, "ctx_1", "worker", &key)
                .await
                .unwrap(),
            "sess_historical_123"
        );
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_manual_retry_gets_a_fresh_policy_budget_on_the_new_job() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let drivers = ClosureDrivers::new(move |_| {
            let number = counter.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                if number <= 3 {
                    return DriverResult::new(
                        DriverOutcome::Retryable,
                        "",
                        "",
                        format!("transient {number}"),
                        "rate_limit",
                    );
                }
                DriverResult::new(
                    DriverOutcome::Success,
                    "sess-manual",
                    "manual recovery done",
                    "",
                    "",
                )
            })
        });
        let mut primary = TargetConfig::new("primary", "codex");
        primary.retry = crate::config::RetryPolicy {
            attempts: 1,
            codes: vec!["rate_limit".to_owned()],
            patterns: Vec::new(),
        };
        let harness = Harness::build_with(
            vec![primary],
            drivers,
            |_| {},
            RuntimeOptions::default(),
            true,
        )
        .await;
        let id = harness.submit("manual retry budget test").await;
        assert_eq!(harness.finish(&id).await, JobState::Failed);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let retried = harness
            .runtime
            .submit_from_job(&id, &harness.project.id, "primary", None, None)
            .await
            .unwrap()
            .job_id;
        assert_eq!(harness.finish(&retried).await, JobState::Succeeded);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_job_submission_succeeds_without_runtime_mutations() {
        let fr = FileRuntime::idle(SINGLE).await;
        let submission = fr.submit("advise", "test prompt").await.unwrap();
        assert!(!submission.job_id.is_empty());
        let stored = fr
            .runtime
            .database
            .job_record(&submission.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text_of(&stored, "state"), "queued");
        fr.runtime.shutdown().await;
    }

    // ---- retry without a target, over a round-robin profile ----

    async fn round_robin_failed_job() -> (FileRuntime, JobView) {
        let drivers = super::tests::outcome_drivers(&["b"]);
        let fr = FileRuntime::new(ROUND_ROBIN, true, drivers).await;
        let mut jobs = Vec::new();
        for session in ["s1", "s2"] {
            let request = SubmitRequest {
                session: session.to_owned(),
                ..SubmitRequest::new(fr.project.id.clone(), "advise", session)
            };
            let id = fr.runtime.submit(request).await.unwrap().job_id;
            jobs.push(fr.runtime.wait_job(&id, secs(10)).await.unwrap());
        }
        assert_eq!(jobs[0].target_id, "a");
        assert_eq!(jobs[1].target_id, "b");
        assert_eq!(jobs[1].state, JobState::Failed);
        let failed = jobs.pop().unwrap();
        (fr, failed)
    }

    #[tokio::test]
    async fn a_retry_without_a_target_pins_the_stored_routed_next_target() {
        let (fr, failed) = round_robin_failed_job().await;
        assert_eq!(failed.result.next_target.as_deref(), Some("a"));
        let retried = fr
            .runtime
            .submit_from_job(&failed.id, &fr.project.id, "", None, None)
            .await
            .unwrap();
        let plan = plan_json(&fr.runtime, &retried.job_id).await;
        assert_eq!(plan["selection"]["targets"], json!(["a"]));
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_without_a_target_ignores_a_stored_next_target_missing_from_the_plan() {
        let (fr, failed) = round_robin_failed_job().await;
        let id = failed.id.clone();
        fr.runtime
            .database
            .write(move |tx| tx.execute("UPDATE jobs SET next_target='gone' WHERE id=?", [id]))
            .await
            .unwrap();
        let error = fr
            .runtime
            .submit_from_job(&failed.id, &fr.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert!(
            error
                .to_string()
                .contains("No target follows the job's target in profile order."),
            "{error}"
        );
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_retry_without_a_target_keeps_the_availability_check_for_the_stored_next_target() {
        let (fr, failed) = round_robin_failed_job().await;
        let first = fr.plan_targets("advise").await.remove(0);
        fr.runtime
            .database
            .record_target_failure(
                &target_execution_key(&first),
                "2999-01-01T00:00:00+00:00",
                crate::store::health::FailureOptions {
                    immediate: true,
                    base_cooldown_s: 60,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let before = fr.job_count().await;
        let error = fr
            .runtime
            .submit_from_job(&failed.id, &fr.project.id, "", None, None)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert_eq!(fr.job_count().await, before);
        fr.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn wait_is_correct_when_its_signals_were_evicted() {
        let gate = Arc::new(Semaphore::new(0));
        let driver_gate = gate.clone();
        let drivers = ClosureDrivers::new(move |_| {
            let gate = driver_gate.clone();
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                ok()
            })
        });
        let harness = Harness::start(drivers).await;
        let id = harness.submit("x").await;
        let runtime = harness.runtime.clone();
        let ids = [id.clone()];
        let waiter = tokio::spawn(async move { runtime.wait(&ids, secs(10)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..3000 {
            harness.runtime.hub.publish(&id, "queued");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished());

        gate.add_permits(1);
        let result = tokio::time::timeout(secs(10), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(result.ready);
        assert_eq!(result.job.state, JobState::Succeeded);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_runner_stops_when_the_start_compare_and_set_fails() {
        let drivers = ClosureDrivers::succeeding();
        let harness = Harness::idle(drivers.clone()).await;
        let id = harness.submit("inspect").await;
        // A cancel won the queued job before the runner could start it.
        harness
            .runtime
            .database
            .finish_job(&id, "cancelled", Default::default())
            .await
            .unwrap();
        harness
            .runtime
            .runner
            .run(&id, &refract_agent_cli::transport::CancelToken::new())
            .await;
        assert_eq!(drivers.call_count(), 0);
        assert_eq!(harness.state(&id).await, JobState::Cancelled);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn no_terminal_is_published_for_a_reserved_dispatch_that_returns_in_shutdown() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let id = harness.submit("inspect").await;
        let signals = runtime.hub.subscribe([id.clone()]);
        runtime.closing.store(true, Ordering::SeqCst);
        runtime.scheduler.start().await;
        eventually(|| async { runtime.scheduler.task_count() == 0 }).await;
        assert_eq!(harness.state(&id).await, JobState::Queued);
        assert!(signals.drain().iter().all(|signal| signal.1 != "terminal"));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn an_unknown_job_id_is_rejected_in_both_orders() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let id = harness.submit("inspect").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        for ids in [
            vec!["missing".to_owned(), id.clone()],
            vec![id.clone(), "missing".to_owned()],
        ] {
            let error = harness.runtime.wait(&ids, secs(1)).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::UnknownJob);
        }
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_job_does_not_wait_for_a_blocked_answer_delivery() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let id = harness.submit("inspect").await;
        runtime.database.start_job(&id).await.unwrap();
        let token = runtime
            .ask_registry
            .issue_token_with(&id, 0.0, None, None, 0.0);
        let asking = runtime.clone();
        let (ask_token, ask_job) = (token.clone(), id.clone());
        let asker = tokio::spawn(async move {
            let _ = ask_job;
            asking.ask_registry.ask(&ask_token, "q?", 30.0, None).await
        });
        eventually(|| async {
            runtime
                .ask_registry
                .get_pending(&id)
                .await
                .unwrap()
                .is_some()
        })
        .await;

        let parked = park_writer(&runtime.database).await;
        let answering = runtime.clone();
        let answer_job = id.clone();
        let answerer = tokio::spawn(async move {
            answering
                .job_answer(&answer_job, "yes", None, "coordinator")
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        // The cancel needs no write, so it returns while the answer write is queued behind the parked one.
        let status = tokio::time::timeout(secs(3), runtime.cancel_job(&id))
            .await
            .expect("cancel_job waited for the blocked answer delivery")
            .unwrap();
        assert_eq!(status, CancelStatus::Requested);
        parked.release();
        let _ = answerer.await.unwrap();
        let _ = tokio::time::timeout(secs(5), asker).await.unwrap().unwrap();
        runtime.shutdown().await;
    }

    fn progress_steps(statuses: &[&str]) -> Vec<crate::scheduling::progress::ProgressStep> {
        statuses
            .iter()
            .enumerate()
            .map(
                |(index, status)| crate::scheduling::progress::ProgressStep {
                    title: format!("Step {}", index + 1),
                    status: (*status).to_owned(),
                },
            )
            .collect()
    }

    async fn with_progress_expiry(expiry: f64, idle: f64) -> Harness {
        Harness::build(
            ClosureDrivers::succeeding(),
            |_| {},
            RuntimeOptions {
                progress_expiry: Some((expiry, idle)),
                ..RuntimeOptions::default()
            },
            true,
        )
        .await
    }

    fn has_progress(signals: &[(String, String)]) -> bool {
        signals.contains(&(String::new(), "progress".to_owned()))
    }

    #[tokio::test]
    async fn runtime_progress_publishes_a_signal_expires_and_ignores_a_stale_expiry() {
        let harness = with_progress_expiry(0.05, 3600.0).await;
        let runtime = &harness.runtime;
        let sub = runtime.hub.subscribe_all();
        runtime.publish_progress("/repo/one", "Run 1", &progress_steps(&["done"]), None);
        assert!(sub.wait(Some(secs(1))).await);
        assert!(has_progress(&sub.drain()));
        sub.clear();

        // Replace the list with an unfinished one before the expiry of the first one fires.
        runtime.publish_progress(
            "/repo/one",
            "Run 2",
            &progress_steps(&["in_progress"]),
            None,
        );
        assert!(sub.wait(Some(secs(1))).await);
        sub.drain();
        sub.clear();

        // The replacement stays intact past the original expiry, and no expiry signal fires.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let snapshots = runtime.progress_board.snapshots(now_secs());
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].title, "Run 2");
        assert!(snapshots[0].finished_at.is_none());
        assert!(sub.drain().is_empty());

        runtime.publish_progress(
            "/repo/one",
            "Run 2",
            &progress_steps(&["done", "skipped"]),
            None,
        );
        assert!(sub.wait(Some(secs(1))).await);
        sub.drain();
        sub.clear();
        assert!(sub.wait(Some(secs(1))).await);
        assert!(has_progress(&sub.drain()));
        assert!(runtime.progress_board.snapshots(now_secs()).is_empty());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_idle_expiry_and_close_progress_send_the_progress_signal() {
        let harness = with_progress_expiry(3600.0, 0.4).await;
        let runtime = &harness.runtime;
        let sub = runtime.hub.subscribe_all();
        runtime.publish_progress(
            "/repo/idle",
            "Stopped run",
            &progress_steps(&["in_progress"]),
            None,
        );
        assert!(sub.wait(Some(secs(1))).await);
        sub.drain();
        sub.clear();

        // The idle timer drops the unfinished snapshot and signals the dashboard.
        assert!(sub.wait(Some(secs(3))).await);
        assert!(has_progress(&sub.drain()));
        sub.clear();
        assert!(runtime.progress_board.snapshots(now_secs()).is_empty());

        runtime.publish_progress(
            "/repo/open",
            "Open run",
            &progress_steps(&["in_progress"]),
            None,
        );
        assert!(sub.wait(Some(secs(1))).await);
        sub.drain();
        sub.clear();
        let updated_at = runtime.progress_board.snapshots(now_secs())[0]
            .updated_at
            .clone();

        assert!(!runtime.close_progress("/repo/open", "2000-01-01T00:00:00+00:00"));
        assert!(sub.drain().is_empty());
        assert!(runtime.close_progress("/repo/open", &updated_at));
        assert!(sub.wait(Some(secs(1))).await);
        assert!(has_progress(&sub.drain()));
        assert!(runtime.progress_board.snapshots(now_secs()).is_empty());
        assert_eq!(runtime.progress_timer_count(), 0);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_expiry_signals_when_a_read_pruned_the_entry_first() {
        let harness = with_progress_expiry(3600.0, 0.3).await;
        let runtime = &harness.runtime;
        let sub = runtime.hub.subscribe_all();
        runtime.publish_progress(
            "/repo/pruned",
            "Stopped run",
            &progress_steps(&["in_progress"]),
            None,
        );
        assert!(sub.wait(Some(secs(1))).await);
        sub.drain();
        sub.clear();

        // An overview read prunes the entry before its timer fires.
        assert!(
            runtime
                .progress_board
                .snapshots(now_secs() + 1.0)
                .is_empty()
        );
        assert!(sub.wait(Some(secs(3))).await);
        assert!(has_progress(&sub.drain()));
        runtime.shutdown().await;
    }

    #[test]
    fn runtime_publish_progress_works_without_a_running_loop() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config = crate::runner::attempts::harness::config_for(&home, vec![target("primary")]);
        let runtime = Runtime::build(config, home, RuntimeOptions::default()).unwrap();
        runtime.publish_progress(
            "/repo/offline",
            "Run offline",
            &progress_steps(&["done"]),
            Some(50.0),
        );
        let snapshots = runtime.progress_board.snapshots(55.0);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].title, "Run offline");
        assert_eq!(runtime.progress_timer_count(), 0);
    }
}

#[cfg(test)]
mod session_ask_sweep_cases {
    //! The runtime sweep of session asks.

    use std::sync::Mutex as StdMutex;

    use serde_json::json;

    use super::test_support::*;
    use super::*;

    struct TestClock(StdMutex<f64>);

    impl TestClock {
        fn advance(&self, seconds: f64) {
            *self.0.lock().unwrap() += seconds;
        }
    }

    #[tokio::test]
    async fn runtime_sweep_closes_a_lapsed_ask_and_stops_on_shutdown() {
        let clock = Arc::new(TestClock(StdMutex::new(1000.0)));
        let source = clock.clone();
        let harness = Harness::build(
            ClosureDrivers::succeeding(),
            |config| config.session_ask_timeout_s = 30,
            RuntimeOptions {
                sweep_interval: Some(Duration::from_millis(20)),
                session_ask_clock: Some(Arc::new(move || *source.0.lock().unwrap())),
                ..RuntimeOptions::default()
            },
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let ask = runtime.session_asks.create_question(
            "s1",
            "/work",
            vec![json!({
                "question": "Which color?",
                "header": "Color",
                "options": [
                    {"label": "Red", "description": "warm"},
                    {"label": "Blue", "description": "cool"},
                ],
                "multiSelect": false,
            })],
        );
        let sub = runtime.hub.subscribe_all();
        sub.drain();
        sub.clear();
        clock.advance(61.0);

        assert!(sub.wait(Some(Duration::from_secs(2))).await);
        assert!(
            sub.drain()
                .contains(&(String::new(), "session_question".to_owned()))
        );
        // The 30 s config deadline passes before the 60 s lease, so this also shows the config wiring.
        let state = runtime.session_asks.get(&ask.id).unwrap().state;
        assert_eq!(
            state,
            crate::scheduling::session_asks::SessionAskState::Expired
        );
        assert!(locked(&runtime.session_asks_task).is_some());

        runtime.shutdown().await;
        assert!(locked(&runtime.session_asks_task).is_none());
    }
}

#[cfg(test)]
mod ported_cases {
    use std::collections::BTreeMap;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Value, json};
    use tokio::sync::Semaphore;

    use super::test_support::*;
    use super::*;
    use crate::runner::attempts::harness::{ok, target, target_with};
    use crate::runner::planning::target_execution_key;
    use crate::runner::submission::SubmitRequest;
    use crate::runner::test_support::{capture_logs, install_launcher};
    use crate::scheduling::asks::{AskError, NO_ANSWER_TEXT};

    // ---- environment binding through the real driver ----

    const FAKE_CODEX: &str = r#"import json, os, pathlib, sys
if '--help' in sys.argv:
    print('--json')
    raise SystemExit(0)
keys = ('HOME', 'SystemRoot', 'SHARED_ONLY', 'PROJECT_ONLY', 'LOCAL_ONLY', 'LAYERED', 'REFRACT_ASK_URL', 'REFRACT_ASK_TOKEN')
pathlib.Path(sys.argv[1]).write_text(json.dumps({key: os.environ.get(key) for key in keys}))
if '-o' in sys.argv:
    pathlib.Path(sys.argv[sys.argv.index('-o') + 1]).write_text('fake provider response')
print(json.dumps({'type': 'thread.started', 'thread_id': '00000000-0000-4000-8000-000000000001'}))
print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': 'synthetic success'}}))
"#;

    #[tokio::test]
    async fn the_project_environment_overlay_reaches_the_worker_process_and_is_not_stored_or_logged()
     {
        let (_guard, events) = capture_logs();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = dir.path().join("project");
        let bin_dir = dir.path().join("bin");
        let codex_home = dir.path().join("codex-home");
        for folder in [
            &home,
            &root.join(".refract"),
            &bin_dir,
            &codex_home.join("sessions"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let script = dir.path().join("fake_codex.py");
        let captured = dir.path().join("child-environment.json");
        std::fs::write(&script, FAKE_CODEX).unwrap();
        install_launcher(
            &bin_dir,
            "codex",
            &script,
            &[captured.to_string_lossy().into_owned()],
        );
        let source = format!(
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\nenv = {{ SHARED_ONLY = \"SYNTHETIC_global\", LOCAL_ONLY = \"SYNTHETIC_local\", LAYERED = \"SYNTHETIC_target\", CODEX_HOME = '{}' }}\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n",
            codex_home.display()
        );
        std::fs::write(home.join("config.toml"), source).unwrap();
        std::fs::write(
            root.join(".refract").join("config.toml"),
            "[[targets]]\nid = \"primary\"\nenv = { SHARED_ONLY = \"SYNTHETIC_project\", PROJECT_ONLY = \"SYNTHETIC_project_only\", LAYERED = \"SYNTHETIC_project_layer\" }\n",
        )
        .unwrap();
        let config = crate::config::load_config_at(&home.join("config.toml"), &home).unwrap();
        let options = RuntimeOptions {
            drivers: Some(FakeCliDrivers::new(&bin_dir)),
            ..RuntimeOptions::default()
        };
        let runtime = Runtime::build(config, home, options).unwrap();
        runtime.start_services().await.unwrap();
        let project = runtime
            .resolve_project(&root.to_string_lossy())
            .await
            .unwrap();

        let id = runtime
            .submit(SubmitRequest::new(
                project.id.clone(),
                "worker",
                "exercise fake codex",
            ))
            .await
            .unwrap()
            .job_id;
        let job = runtime
            .wait_job(&id, Duration::from_secs(60))
            .await
            .unwrap();

        assert_eq!(job.state, JobState::Succeeded, "{:?}", job.result.error);
        let child: BTreeMap<String, Option<String>> =
            serde_json::from_str(&std::fs::read_to_string(&captured).unwrap()).unwrap();
        let value = |key: &str| child[key].as_deref().unwrap_or_default();
        let inherited = if cfg!(windows) { "SystemRoot" } else { "HOME" };
        assert_eq!(value(inherited), std::env::var(inherited).unwrap());
        assert_eq!(value("SHARED_ONLY"), "SYNTHETIC_project");
        assert_eq!(value("PROJECT_ONLY"), "SYNTHETIC_project_only");
        assert_eq!(value("LOCAL_ONLY"), "SYNTHETIC_local");
        assert_eq!(value("LAYERED"), "SYNTHETIC_project_layer");
        assert_eq!(
            value("REFRACT_ASK_URL"),
            format!("http://{}:{}/ask", runtime.config.host, runtime.config.port)
        );
        assert!(!value("REFRACT_ASK_TOKEN").is_empty());
        let record = runtime.database.job_record(&id).await.unwrap().unwrap();
        assert!(
            !serde_json::to_string(&record)
                .unwrap()
                .contains("SYNTHETIC_")
        );
        assert!(!format!("{:?}", events.lock().unwrap()).contains("SYNTHETIC_"));
        assert!(std::env::var_os("PROJECT_ONLY").is_none());
        runtime.shutdown().await;
    }

    // ---- ask token ----

    #[tokio::test]
    async fn the_ask_token_is_revoked_and_absent_from_the_logs_and_the_job_row() {
        let (_guard, events) = capture_logs();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = seen.clone();
        let drivers = ClosureDrivers::new(move |call| {
            locked(&sink).push(call.request.env["REFRACT_ASK_TOKEN"].clone());
            Box::pin(async { ok() })
        });
        let harness = Harness::start(drivers).await;
        let id = harness.submit("do work").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        let runtime = &harness.runtime;

        let token = locked(&seen)[0].clone();
        assert!(matches!(
            runtime.ask_registry.validate_token(&token, None),
            Err(AskError::Auth(_))
        ));
        let logs = format!("{:?}", events.lock().unwrap());
        assert!(logs.contains("target.attempt_started"));
        assert!(!logs.contains(&token));
        let record = runtime.database.job_record(&id).await.unwrap().unwrap();
        assert!(!serde_json::to_string(&record).unwrap().contains(&token));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_ask_token_of_an_attempt_is_bound_to_that_attempt() {
        let slot: Arc<OnceLock<Weak<Runtime>>> = Arc::default();
        let source = slot.clone();
        let drivers = ClosureDrivers::new(move |call| {
            let runtime = source.get().and_then(Weak::upgrade).unwrap();
            Box::pin(async move {
                let token = call.request.env["REFRACT_ASK_TOKEN"].clone();
                let steps = json!([{"title": "bound", "status": "in_progress"}]);
                assert!(
                    runtime
                        .ask_registry
                        .update_steps(&token, steps)
                        .await
                        .unwrap()
                );
                ok()
            })
        });
        let harness = Harness::start(drivers).await;
        slot.set(Arc::downgrade(&harness.runtime)).unwrap();
        let id = harness.submit("do work").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);

        let job_id = id.clone();
        let stored: Vec<Option<String>> = harness
            .runtime
            .database
            .read(move |conn| {
                let mut statement =
                    conn.prepare("SELECT steps FROM attempts WHERE job_id=? ORDER BY seq")?;
                statement.query_map([job_id], |row| row.get(0))?.collect()
            })
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].as_deref().unwrap().contains("bound"));
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_runtime_cancel_releases_the_pending_ask_and_rejects_its_token() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let id = harness.submit("work").await;
        runtime.database.start_job(&id).await.unwrap();
        let token = runtime
            .ask_registry
            .issue_token_with(&id, 0.0, None, None, 0.0);
        let asking = runtime.clone();
        let ask_token = token.clone();
        let asker = tokio::spawn(async move {
            asking
                .ask_registry
                .ask(&ask_token, "Pending question", 10.0, None)
                .await
        });
        eventually(|| async { runtime.ask_registry.has_pending(&id).await.unwrap() }).await;

        runtime.cancel(&id).await.unwrap();

        assert_eq!(asker.await.unwrap().unwrap(), NO_ANSWER_TEXT);
        assert!(!runtime.ask_registry.has_pending(&id).await.unwrap());
        assert!(matches!(
            runtime
                .ask_registry
                .ask(&token, "After cancellation", 1.0, None)
                .await,
            Err(AskError::Auth(_))
        ));
        runtime.shutdown().await;
    }

    // ---- admission ----

    #[tokio::test]
    async fn a_submit_dropped_mid_call_still_commits_and_runs_the_job() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let runtime = harness.runtime.clone();
        let parked = park_writer(&runtime.database).await;
        let request = harness.request("advise", "cancel mid submit");
        let submitting = runtime.clone();
        let caller = tokio::spawn(async move { submitting.submit(request).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!caller.is_finished());
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        let project = harness.project.id.clone();
        assert!(runtime.database.jobs(&project).await.unwrap().is_empty());

        parked.release();

        eventually(|| async {
            let jobs = runtime.database.jobs(&project).await.unwrap();
            jobs.len() == 1 && jobs[0].state == JobState::Succeeded
        })
        .await;
        runtime.shutdown().await;
    }

    // ---- checkpoint restore guard ----

    #[tokio::test]
    async fn a_restore_is_refused_while_a_checkout_job_runs() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let runtime = &harness.runtime;
        let id = harness.submit("block").await;
        drivers.wait_calls(1).await;
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();

        let error = runtime
            .restore_checkpoint(&harness.project.id, move || {
                flag.store(true, Ordering::SeqCst)
            })
            .await
            .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("checkout job"), "{}", error.message);
        assert!(!ran.load(Ordering::SeqCst));
        runtime.cancel(&id).await.unwrap();
        harness.finish(&id).await;
        let flag = ran.clone();
        runtime
            .restore_checkpoint(&harness.project.id, move || {
                flag.store(true, Ordering::SeqCst)
            })
            .await
            .unwrap();
        assert!(ran.load(Ordering::SeqCst));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn a_submit_is_refused_while_a_restore_runs() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let runtime = harness.runtime.clone();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let restoring = runtime.clone();
        let project = harness.project.id.clone();
        let restore = tokio::spawn(async move {
            restoring
                .restore_checkpoint(&project, move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                })
                .await
        });
        entered_rx.await.unwrap();

        let error = runtime
            .submit(harness.request("advise", "x"))
            .await
            .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidState);
        assert!(error.message.contains("restore"), "{}", error.message);
        release_tx.send(()).unwrap();
        restore.await.unwrap().unwrap();
        let id = harness.submit("after").await;
        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        runtime.shutdown().await;
    }

    // ---- quota gate and phase sessions ----

    #[tokio::test]
    async fn the_runtime_gates_targets_with_its_quota_reader() {
        let drivers = ClosureDrivers::succeeding();
        let options = RuntimeOptions {
            quota_reader: Some(Arc::new(|provider| {
                let full = provider == "codex";
                let windows: Vec<Value> = full
                    .then(|| json!({"id": "5h", "label": "5h", "used_percent": 99, "window_minutes": 300, "resets_at": null}))
                    .into_iter()
                    .collect();
                Ok(json!({
                    "id": provider, "label": provider, "status": if full { "ok" } else { "disabled" },
                    "stale": false, "fetched_at": null, "hint": "", "windows": windows,
                }))
            })),
            ..RuntimeOptions::default()
        };
        let harness = Harness::build_with(
            vec![target_with("a", "codex"), target("b")],
            drivers.clone(),
            |_| {},
            options,
            true,
        )
        .await;

        let id = harness.submit("gated").await;

        assert_eq!(harness.finish(&id).await, JobState::Succeeded);
        let called: Vec<String> = locked(&drivers.calls)
            .iter()
            .map(|(target, _)| target.clone())
            .collect();
        assert_eq!(called, ["b"]);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn two_wave_phases_run_at_once_and_a_second_job_of_one_phase_waits() {
        let release = Arc::new(Semaphore::new(0));
        let gate = release.clone();
        let drivers = ClosureDrivers::new(move |call| {
            let gate = gate.clone();
            Box::pin(async move {
                let label = ["p1a", "p2a", "p1b"]
                    .into_iter()
                    .find(|label| call.request.prompt.contains(&format!("LABEL:{label}")))
                    .unwrap();
                // A closed semaphore is an open gate.
                let _ = gate.acquire().await;
                let mut result = ok();
                result.session_id = format!("sid-{label}");
                result
            })
        });
        let mut primary = target("primary");
        primary.max_concurrency = 4;
        let harness = Harness::build_with(
            vec![primary.clone()],
            drivers.clone(),
            |config| config.max_jobs = 4,
            RuntimeOptions::default(),
            true,
        )
        .await;
        let runtime = &harness.runtime;
        let project = &harness.project.id;
        let phases = [1, 2]
            .map(|number| json!({"number": number, "title": "Phase", "files": [format!("f{number}")], "depends_on": []}));
        let board = runtime
            .database
            .create_board(project, "plan", phases.to_vec())
            .await
            .unwrap();
        runtime
            .database
            .write_board_state(
                &board.id,
                board.revision,
                None,
                Some(json!({"wave": [1, 2]})),
            )
            .await
            .unwrap();
        let submit = |label: &str, phase: i64| {
            let mut request = harness.request("worker", &format!("LABEL:{label}"));
            request.session = "plan".to_owned();
            request.phase = Some(phase);
            async move { runtime.submit(request).await.unwrap().job_id }
        };

        let first = submit("p1a", 1).await;
        let second = submit("p2a", 2).await;
        drivers.wait_calls(2).await;
        assert_eq!(harness.state(&first).await, JobState::Running);
        assert_eq!(harness.state(&second).await, JobState::Running);
        let third = submit("p1b", 1).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(harness.state(&third).await, JobState::Queued);
        assert_eq!(drivers.call_count(), 2);

        release.close();

        for id in [&first, &second, &third] {
            assert_eq!(harness.finish(id).await, JobState::Succeeded);
            let record = runtime.database.job_record(id).await.unwrap().unwrap();
            assert_eq!(record["session"], "plan");
        }
        let key = target_execution_key(&primary);
        for (session, stored) in [("plan:phase:1", "sid-p1b"), ("plan:phase:2", "sid-p2a")] {
            assert_eq!(
                runtime
                    .database
                    .session(project, session, "worker", &key)
                    .await
                    .unwrap(),
                stored
            );
        }
        runtime.shutdown().await;
    }
}

#[cfg(test)]
mod notification_cases {
    //! The session ask notifications and the update notifier inside a runtime.

    use std::sync::OnceLock;
    use std::sync::mpsc;

    use serde_json::json;

    use super::test_support::*;
    use super::*;
    use crate::runner::test_support::{capture_logs, events_named};
    use crate::scheduling::session_asks::SessionAskState;
    use crate::scheduling::updates::{UPDATE_INITIAL_DELAY_S, UPDATE_POLL_INTERVAL_S};

    #[derive(Default)]
    struct Asks {
        sent: Mutex<Vec<(String, String)>>,
        panics: AtomicBool,
        /// Each send waits for a message or for the end of the sender.
        gate: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl SessionAskNotifier for Asks {
        fn send(&self, kind: &str, project_name: &str) -> bool {
            locked(&self.sent).push((kind.to_owned(), project_name.to_owned()));
            if let Some(gate) = locked(&self.gate).as_ref() {
                let _ = gate.recv_timeout(Duration::from_secs(5));
            }
            assert!(
                !self.panics.load(Ordering::SeqCst),
                "no notification daemon"
            );
            true
        }
    }

    async fn sweeping(asks: &Arc<Asks>, enabled: bool, clock: Option<Clock>) -> Harness {
        Harness::build(
            ClosureDrivers::succeeding(),
            move |config| {
                config.session_ask_timeout_s = 600;
                config.notifications.enabled = enabled;
            },
            RuntimeOptions {
                sweep_interval: Some(Duration::from_millis(20)),
                session_ask_notifier: Some(asks.clone()),
                session_ask_clock: clock,
                ..RuntimeOptions::default()
            },
            true,
        )
        .await
    }

    fn ask(harness: &Harness, session: &str, cwd: &str) -> String {
        let question = json!({
            "question": "Secret question text?",
            "options": [{"label": "A"}],
            "multiSelect": false,
        });
        harness
            .runtime
            .session_asks
            .create_question(session, cwd, vec![question])
            .id
    }

    fn pause() -> tokio::time::Sleep {
        tokio::time::sleep(Duration::from_millis(200))
    }

    fn pair(kind: &str, name: &str) -> (String, String) {
        (kind.to_owned(), name.to_owned())
    }

    #[tokio::test]
    async fn each_due_ask_sends_one_notification_without_its_text() {
        let asks = Arc::new(Asks::default());
        let harness = sweeping(&asks, true, None).await;
        ask(&harness, "s1", "/work/alpha");
        ask(&harness, "s2", "/work/beta");
        eventually(|| async { locked(&asks.sent).len() >= 2 }).await;
        pause().await;
        harness.runtime.shutdown().await;

        let mut sent = locked(&asks.sent).clone();
        sent.sort();
        assert_eq!(sent, [pair("question", "alpha"), pair("question", "beta")]);
    }

    #[tokio::test]
    async fn disabled_notifications_send_nothing_and_still_mark_the_ask() {
        let asks = Arc::new(Asks::default());
        let harness = sweeping(&asks, false, None).await;
        let id = ask(&harness, "s1", "/work/alpha");
        let notified = || harness.runtime.session_asks.get(&id).unwrap().notified;
        eventually(|| async { notified() }).await;
        pause().await;
        harness.runtime.shutdown().await;

        assert!(locked(&asks.sent).is_empty());
    }

    #[tokio::test]
    async fn a_failing_ask_notification_is_logged_and_the_sweep_continues() {
        let (_guard, events) = capture_logs();
        let asks = Arc::new(Asks::default());
        asks.panics.store(true, Ordering::SeqCst);
        let harness = sweeping(&asks, true, None).await;
        ask(&harness, "s1", "/work/alpha");
        let warnings = || events_named(&events, "session_ask.desktop_notification_failed");
        eventually(|| async { warnings().len() == 1 }).await;
        ask(&harness, "s2", "/work/beta");
        eventually(|| async { warnings().len() == 2 }).await;
        harness.runtime.shutdown().await;

        assert_eq!(
            *locked(&asks.sent),
            [pair("question", "alpha"), pair("question", "beta")]
        );
        assert_eq!(
            warnings()[0].field("message"),
            "Desktop notification failed"
        );
        assert!(!format!("{:?}", events.lock().unwrap()).contains("Secret"));
    }

    #[tokio::test]
    async fn a_blocked_ask_notification_does_not_stall_the_sweep() {
        let asks = Arc::new(Asks::default());
        let (release, gate) = mpsc::channel();
        *locked(&asks.gate) = Some(gate);
        let now = Arc::new(Mutex::new(1000.0));
        let source = now.clone();
        let harness = sweeping(&asks, true, Some(Arc::new(move || *locked(&source)))).await;
        ask(&harness, "s1", "/work/alpha");
        eventually(|| async { !locked(&asks.sent).is_empty() }).await;

        let other = ask(&harness, "s2", "/work/beta");
        *locked(&now) += 601.0;
        let state = || {
            harness
                .runtime
                .session_asks
                .get(&other)
                .map(|ask| ask.state)
        };
        eventually(|| async { state() == Some(SessionAskState::Expired) }).await;

        drop(release);
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn the_update_notifier_gets_the_home_and_the_live_configuration() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let runtime = &harness.runtime;
        let notifier = &runtime.update_notifier;
        assert_eq!(notifier.home, harness.home);
        assert_eq!(
            notifier.initial_delay,
            Duration::from_secs_f64(UPDATE_INITIAL_DELAY_S)
        );
        assert_eq!(
            notifier.interval,
            Duration::from_secs_f64(UPDATE_POLL_INTERVAL_S)
        );
        assert!(!(notifier.notifications_enabled)());

        let mut config = (*runtime.current()).clone();
        config.notifications.enabled = true;
        runtime.catalogs().current = Arc::new(config);
        assert!((notifier.notifications_enabled)());
    }

    /// Records, at each job notification, whether the update notifier still runs.
    #[derive(Default)]
    struct Watch {
        runtime: OnceLock<Weak<Runtime>>,
        running: Mutex<Vec<bool>>,
    }

    impl JobNotifier for Watch {
        fn notify<'a>(&'a self, _job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            if let Some(runtime) = self.runtime.get().and_then(Weak::upgrade) {
                locked(&self.running).push(runtime.update_notifier.is_running());
            }
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn the_update_notifier_starts_with_the_runtime_and_stops_before_the_scheduler() {
        let watch = Arc::new(Watch::default());
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::build(
            drivers.clone(),
            |_| {},
            RuntimeOptions {
                notifier: Some(watch.clone()),
                ..RuntimeOptions::default()
            },
            true,
        )
        .await;
        watch.runtime.set(Arc::downgrade(&harness.runtime)).unwrap();
        assert!(harness.runtime.update_notifier.is_running());
        harness.submit("wait").await;
        drivers.wait_calls(1).await;
        locked(&watch.running).clear();

        harness.runtime.shutdown().await;

        assert!(!harness.runtime.update_notifier.is_running());
        let running = locked(&watch.running).clone();
        assert!(!running.is_empty() && running.iter().all(|running| !running));
    }
}
