//! The attempt loop.
//!
//! `execute` walks targets in order. On one target, `run_target` runs attempts until the first matching row of the
//! attempt table (`replay::next_step`) says to stop, retry, start a fresh session, resume, or fall back to the next
//! target. A resume runs the failed attempt's own backend conversation once on the same target with
//! `RESUME_PROMPT`, after a quota check. No retry, fresh session, resume, or fallback follows it. The slot and the
//! probe of an attempt go back before the next attempt starts. The session lock is not taken here: the job runner
//! holds it for the whole job, across every attempt and fallback. The last attempt stays `running`. The terminal
//! commit of the job closes it with the job state.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use refract_agent_cli::transport::CancelToken;
use serde_json::{Value, json};

use crate::config::{Config, TargetConfig};
use crate::models::ProjectView;
use crate::runner::agy_catalog::clear_cache_on_error;
use crate::runner::drivers::{DriverOutcome, DriverResult, Drivers};
use crate::runner::instructions::{STEPS_INSTRUCTION, agy_session_dir, remove_run_dir};
use crate::runner::invocation::{Invocation, InvocationParams};
use crate::runner::outcomes::{AttemptOutcome, attempt_outcome, failure_kind};
use crate::runner::planning::{ExecutionPlan, target_execution_key};
use crate::runner::replay::{Attempt, RESUME_PROMPT, Reason, StepContext, next_step, replay_safe};
use crate::runner::routing::{QuotaReader, Router};
use crate::runner::session_scope::phase_session;
use crate::runner::targets::TargetPool;
use crate::runner::tokens::TokenCounters;
use crate::store::attempts::{AttemptOutcome as StoredOutcome, Tokens};
use crate::store::{Database, StoreError};

/// The result that a cancelled attempt reports.
pub fn cancelled_result() -> DriverResult {
    DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled")
}

/// Issues and revokes the tokens of the ask channel of a job.
pub trait AskRegistry: Send + Sync {
    fn issue_token(
        &self,
        job_id: &str,
        agent_timeout_s: u64,
        started_at: f64,
        attempt_id: Option<i64>,
    ) -> String;
    fn revoke_token(&self, job_id: &str);
}

/// The environment of a target and the opaque revision of its configuration. It may block.
pub type EnvResolver = Arc<
    dyn Fn(&ProjectView, &str) -> Result<(BTreeMap<String, String>, String), String> + Send + Sync,
>;

/// The failure of `execute`. It carries the outcome that the job commits, like `_refract_outcome` of Python.
#[derive(Clone, Debug)]
pub struct ExecError {
    pub message: String,
    pub outcome: Option<Box<AttemptOutcome>>,
}

impl ExecError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            outcome: None,
        }
    }
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecError {}

impl From<StoreError> for ExecError {
    fn from(error: StoreError) -> Self {
        ExecError::new(error.to_string())
    }
}

fn monotonic_secs() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn effective_reasoning(plan: &ExecutionPlan, target: &TargetConfig) -> String {
    if plan.selection.reasoning.is_empty() {
        target.reasoning.clone()
    } else {
        plan.selection.reasoning.clone()
    }
}

fn invocation_target(plan: &ExecutionPlan, target: &TargetConfig) -> TargetConfig {
    let mut target = target.clone();
    if let Some(variant) = plan
        .model_overrides
        .get(&target.id)
        .filter(|v| !v.is_empty())
    {
        target.model.clone_from(variant);
    }
    target
}

/// The last attempt of a job: its result and outcome, and the next target when the job ends unrecovered.
#[derive(Clone, Debug)]
pub struct TargetExecutionResult {
    pub result: DriverResult,
    pub target_id: String,
    pub target_key: String,
    pub outcome: AttemptOutcome,
    pub session_key: String,
    pub scoped_session: String,
    pub next_target: Option<String>,
}

impl TargetExecutionResult {
    fn bare(
        result: DriverResult,
        target_id: &str,
        target_key: &str,
        outcome: AttemptOutcome,
    ) -> Self {
        Self {
            result,
            target_id: target_id.to_owned(),
            target_key: target_key.to_owned(),
            outcome,
            session_key: String::new(),
            scoped_session: String::new(),
            next_target: None,
        }
    }
}

/// The arguments of `TargetExecutor::execute`.
pub struct ExecuteParams {
    pub job_id: String,
    pub project: ProjectView,
    pub agent: String,
    pub session: String,
    pub plan: ExecutionPlan,
    pub prompt: String,
    pub cwd: PathBuf,
    pub cancel: CancelToken,
    pub fresh: bool,
    pub phase: Option<i64>,
    pub session_key: Option<String>,
}

/// State one `execute` call carries across its attempts.
struct Job {
    id: String,
    project: ProjectView,
    agent: String,
    session: String,
    plan: ExecutionPlan,
    prompt: String,
    cwd: PathBuf,
    cancel: CancelToken,
    fresh: bool,
    order: Vec<String>,
    started_at: Instant,
    fresh_used: bool,
    resume_used: bool,
    attempts: i64,
    tried: HashSet<String>,
    last: Option<TargetExecutionResult>,
}

/// One target the job runs on: its keys and bound environment.
struct Segment {
    target: TargetConfig,
    target_key: String,
    session_target_key: String,
    scoped_session: String,
    bound_env: BTreeMap<String, String>,
}

struct Finished {
    result: DriverResult,
    counters: Option<TokenCounters>,
    duration_ms: i64,
    attempt_id: Option<i64>,
    streams: bool,
    tool_started: bool,
    replay_safe: bool,
    held_probe: bool,
}

/// What one pass of the attempt loop decided.
struct Stage {
    finished: Finished,
    attempt: Attempt,
    eligible: Vec<String>,
    step: Option<Reason>,
    last: TargetExecutionResult,
}

enum StageResult {
    Cancelled,
    Done(Box<Stage>),
}

struct ProbeState {
    open: bool,
}

/// The attempt loop, the target pool, and the router.
pub struct TargetExecutor {
    pub pool: TargetPool,
    pub invocation: Invocation,
    pub router: Router,
    ask_registry: Option<Arc<dyn AskRegistry>>,
    environment_resolver: Option<EnvResolver>,
}

impl TargetExecutor {
    pub fn new(
        config: Arc<Config>,
        database: Arc<Database>,
        drivers: Arc<dyn Drivers>,
        ask_registry: Option<Arc<dyn AskRegistry>>,
        quota_reader: Option<QuotaReader>,
        environment_resolver: Option<EnvResolver>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak: &std::sync::Weak<TargetExecutor>| {
            let load_source = weak.clone();
            let load = Arc::new(move |target_id: &str| {
                load_source
                    .upgrade()
                    .map_or(0, |executor| executor.pool.target_active(target_id))
            });
            Self {
                pool: TargetPool::new(config, database.clone(), drivers.clone()),
                invocation: Invocation::new(database, drivers),
                router: Router::new(quota_reader, Some(load)),
                ask_registry,
                environment_resolver,
            }
        })
    }

    pub fn database(&self) -> &Arc<Database> {
        &self.pool.database
    }

    pub fn config(&self) -> Arc<Config> {
        self.pool.config()
    }

    pub async fn execute(&self, params: ExecuteParams) -> Result<TargetExecutionResult, ExecError> {
        if params.plan.selection.targets.is_empty() {
            return Ok(self.unavailable());
        }
        let scoped = params
            .session_key
            .clone()
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| phase_session(&params.session, params.phase));
        let sticky = if params.cancel.is_cancelled() {
            String::new()
        } else {
            self.database()
                .sticky_target(&params.project.id, &scoped, &params.agent)
                .await?
        };
        let threshold = self.config().quota_threshold_percent;
        let order = self
            .router
            .route(
                &params.job_id,
                &params.plan,
                &params.agent,
                &sticky,
                params.fresh,
                threshold,
                &params.cancel,
            )
            .await;
        let Some(order) = order else {
            let result = cancelled_result();
            let outcome = attempt_outcome(&result, None, None, None, false, &[]);
            return Ok(TargetExecutionResult::bare(result, "", "", outcome));
        };
        let mut job = Job {
            id: params.job_id,
            project: params.project,
            agent: params.agent,
            session: scoped,
            plan: params.plan,
            prompt: params.prompt,
            cwd: params.cwd,
            cancel: params.cancel,
            fresh: params.fresh,
            order,
            started_at: Instant::now(),
            fresh_used: params.fresh,
            resume_used: false,
            attempts: 0,
            tried: HashSet::new(),
            last: None,
        };
        loop {
            let remaining: Vec<String> = job
                .order
                .iter()
                .filter(|target_id| !job.tried.contains(*target_id))
                .cloned()
                .collect();
            let (target, _) = self
                .pool
                .select_target(&remaining, &job.plan, &job.id)
                .await?;
            let Some(target) = target else {
                return Ok(job.last.take().unwrap_or_else(|| self.unavailable()));
            };
            job.tried.insert(target.id.clone());
            if let Some(finished) = self.run_target(&mut job, &target).await? {
                return Ok(finished);
            }
        }
    }

    fn unavailable(&self) -> TargetExecutionResult {
        let result = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "No admissible target",
            "circuit_open",
        );
        let outcome = attempt_outcome(&result, None, None, None, true, &[]);
        TargetExecutionResult::bare(result, "", "", outcome)
    }

    fn configuration_failure(
        target: &TargetConfig,
        target_key: &str,
        message: &str,
    ) -> TargetExecutionResult {
        let result = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            message,
            "configuration_error",
        );
        let outcome = attempt_outcome(&result, Some(target), None, None, false, &[]);
        TargetExecutionResult::bare(result, &target.id, target_key, outcome)
    }

    /// The bound env and its opaque revision, or a configuration failure after the probe went back.
    async fn resolve_environment(
        &self,
        project: &ProjectView,
        target: &TargetConfig,
        target_key: &str,
        job_id: &str,
    ) -> Result<(BTreeMap<String, String>, String), Box<TargetExecutionResult>> {
        let Some(resolver) = self.environment_resolver.clone() else {
            self.pool.release_probe(target_key, job_id).await;
            return Err(Box::new(Self::configuration_failure(
                target,
                target_key,
                "Target environment configuration is unavailable",
            )));
        };
        let (project_copy, target_id) = (project.clone(), target.id.clone());
        let resolved =
            tokio::task::spawn_blocking(move || resolver(&project_copy, &target_id)).await;
        match resolved {
            Ok(Ok((env, revision_context))) => {
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(format!("{}{revision_context}", project.id).as_bytes());
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                Ok((env, hex[..20].to_owned()))
            }
            _ => {
                self.pool.release_probe(target_key, job_id).await;
                Err(Box::new(Self::configuration_failure(
                    target,
                    target_key,
                    "Target environment configuration is invalid",
                )))
            }
        }
    }

    /// Run attempts on one target. `None` means the job falls back to the next target.
    async fn run_target(
        &self,
        job: &mut Job,
        target: &TargetConfig,
    ) -> Result<Option<TargetExecutionResult>, ExecError> {
        let target_key = target_execution_key(target);
        let outcome = self.attempts_on(job, target, &target_key).await;
        outcome.map_err(|mut error| {
            if error.outcome.is_none() {
                error.outcome = Some(Box::new(Self::error_outcome(
                    &error.message,
                    &invocation_target(&job.plan, target),
                    job.started_at.elapsed(),
                    &[],
                )));
            }
            error
        })
    }

    fn error_outcome(
        message: &str,
        target: &TargetConfig,
        elapsed: Duration,
        tokens: &[TokenCounters],
    ) -> AttemptOutcome {
        let result = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            message,
            "execution_error",
        );
        attempt_outcome(
            &result,
            Some(target),
            Some(elapsed.as_millis() as i64),
            None,
            false,
            tokens,
        )
    }

    async fn attempts_on(
        &self,
        job: &mut Job,
        target: &TargetConfig,
        target_key: &str,
    ) -> Result<Option<TargetExecutionResult>, ExecError> {
        let mut bound_env = BTreeMap::new();
        let mut session_target_key = target_key.to_owned();
        let mut scoped_session = job.session.clone();
        if job.plan.environment_targets.contains(&target.id) {
            match self
                .resolve_environment(&job.project, target, target_key, &job.id)
                .await
            {
                Err(failure) => return Ok(Some(*failure)),
                Ok((env, revision)) => {
                    bound_env = env;
                    session_target_key = format!("{target_key}:env:{revision}");
                    scoped_session = format!("{}:env:{revision}", job.session);
                }
            }
        }
        let health = self.database().target_health(target_key).await?;
        let segment = Segment {
            target: target.clone(),
            target_key: target_key.to_owned(),
            session_target_key,
            scoped_session,
            bound_env,
        };
        let held_probe = health.probe_job_id == job.id;
        let mut probe = ProbeState { open: held_probe };
        let outcome = self
            .attempts_loop(job, &segment, held_probe, &mut probe)
            .await;
        // The target scope ends here: the probe goes back when an attempt still holds it.
        self.release_probe(&mut probe, target_key, &job.id).await;
        outcome
    }

    async fn release_probe(&self, probe: &mut ProbeState, target_key: &str, job_id: &str) {
        if probe.open {
            probe.open = false;
            self.pool.release_probe(target_key, job_id).await;
        }
    }

    async fn attempts_loop(
        &self,
        job: &mut Job,
        segment: &Segment,
        mut held_probe: bool,
        probe: &mut ProbeState,
    ) -> Result<Option<TargetExecutionResult>, ExecError> {
        let target = &segment.target;
        let target_key = segment.target_key.as_str();
        let mut reason = if job.tried.len() > 1 {
            Reason::Fallback.as_str()
        } else {
            "initial"
        };
        let mut retries_done = 0u64;
        let mut session_id = if job.fresh {
            String::new()
        } else {
            self.database()
                .session(
                    &job.project.id,
                    &segment.scoped_session,
                    &job.agent,
                    &segment.session_target_key,
                )
                .await?
        };
        loop {
            if reason == Reason::FreshSession.as_str() {
                session_id.clear();
            }
            let stage = self
                .attempt_stage(job, segment, &session_id, reason, held_probe, retries_done)
                .await;
            // The attempt scope ends here: the slot went back with the stage, and the probe goes back now.
            self.release_probe(probe, target_key, &job.id).await;
            let stage = match stage? {
                StageResult::Cancelled => {
                    return Ok(Some(
                        self.cancelled(&invocation_target(&job.plan, target), target_key),
                    ));
                }
                StageResult::Done(stage) => *stage,
            };
            let Stage {
                finished,
                attempt,
                eligible,
                mut step,
                mut last,
            } = stage;
            if step == Some(Reason::Resume) {
                let gated = self
                    .router
                    .resume_gated(
                        &job.id,
                        &job.plan,
                        &target.id,
                        self.config().quota_threshold_percent,
                        &job.cancel,
                    )
                    .await;
                match gated {
                    None => {
                        return Ok(Some(
                            self.cancelled(&invocation_target(&job.plan, target), target_key),
                        ));
                    }
                    Some(true) => {
                        step = None;
                        last = self.last_result(job, segment, &finished, eligible.first().cloned());
                        job.last = Some(last.clone());
                        self.record_health(job, segment, &finished).await?;
                    }
                    Some(false) => {}
                }
            }
            if matches!(
                step,
                Some(Reason::Retry | Reason::FreshSession | Reason::Resume)
            ) {
                // Each attempt owns the probe it runs under: take the admission of the target again.
                let (admitted, held) = self.pool.readmit_target(target, &job.id).await?;
                held_probe = held;
                probe.open = held;
                if !admitted {
                    let resume_used = job.resume_used || step == Some(Reason::Resume);
                    step = next_step(
                        &attempt,
                        &StepContext {
                            policy: &target.retry,
                            retries_done: target.retry.attempts,
                            fresh_used: true,
                            target_remains: !eligible.is_empty(),
                            cancelled: job.cancel.is_cancelled(),
                            resume_used,
                        },
                    );
                    let next = if step.is_some() {
                        None
                    } else {
                        eligible.first().cloned()
                    };
                    last = self.last_result(job, segment, &finished, next);
                    job.last = Some(last.clone());
                    self.record_health(job, segment, &finished).await?;
                }
            }
            if step.is_some()
                && let Some(attempt_id) = finished.attempt_id
            {
                self.database()
                    .finish_attempt(
                        attempt_id,
                        "failed",
                        StoredOutcome {
                            failure_kind: attempt.failure_kind.clone(),
                            replay_safe: finished.replay_safe,
                            model: last.outcome.model.clone(),
                            duration_ms: Some(finished.duration_ms),
                            tokens: tokens_of(&last.outcome),
                        },
                    )
                    .await?;
            }
            let Some(next) = step else {
                return Ok(Some(last));
            };
            if next == Reason::Fallback {
                return Ok(None);
            }
            if next == Reason::Retry {
                retries_done += 1;
            }
            job.fresh_used = job.fresh_used || next == Reason::FreshSession;
            if next == Reason::Resume {
                session_id.clone_from(&finished.result.session_id);
                job.resume_used = true;
            }
            reason = next.as_str();
        }
    }

    /// One pass of the attempt loop: take a slot, run the attempt, and read the next step.
    async fn attempt_stage(
        &self,
        job: &mut Job,
        segment: &Segment,
        session_id: &str,
        reason: &str,
        held_probe: bool,
        retries_done: u64,
    ) -> Result<StageResult, ExecError> {
        let target = &segment.target;
        let Some(_capacity) = self.pool.enter_capacity(target, &job.cancel).await else {
            return Ok(StageResult::Cancelled);
        };
        let finished = self
            .attempt(job, segment, session_id, reason, held_probe)
            .await?;
        let result = &finished.result;
        let attempt = Attempt {
            outcome: result.outcome.as_str().to_owned(),
            failure_kind: failure_kind(result, false).map(str::to_owned),
            error_code: result.error_code.clone(),
            error: result.error.clone(),
            replay_safe: finished.replay_safe,
            session_id: result.session_id.clone(),
            streams: finished.streams,
        };
        let remaining: Vec<String> = job
            .order
            .iter()
            .filter(|target_id| !job.tried.contains(*target_id))
            .cloned()
            .collect();
        let eligible = self.pool.eligible_targets(&remaining, &job.plan).await?;
        let step = next_step(
            &attempt,
            &StepContext {
                policy: &target.retry,
                retries_done,
                fresh_used: job.fresh_used,
                target_remains: !eligible.is_empty(),
                cancelled: job.cancel.is_cancelled(),
                resume_used: job.resume_used,
            },
        );
        let next = if step.is_some() {
            None
        } else {
            eligible.first().cloned()
        };
        let last = self.last_result(job, segment, &finished, next);
        job.last = Some(last.clone());
        if step.is_none() || step == Some(Reason::Fallback) {
            self.record_health(job, segment, &finished).await?;
        }
        Ok(StageResult::Done(Box::new(Stage {
            finished,
            attempt,
            eligible,
            step,
            last,
        })))
    }

    fn last_result(
        &self,
        job: &Job,
        segment: &Segment,
        finished: &Finished,
        next_target: Option<String>,
    ) -> TargetExecutionResult {
        let counters: Vec<TokenCounters> = finished.counters.iter().cloned().collect();
        let outcome = attempt_outcome(
            &finished.result,
            Some(&invocation_target(&job.plan, &segment.target)),
            Some(finished.duration_ms),
            Some(finished.replay_safe),
            false,
            &counters,
        );
        TargetExecutionResult {
            result: finished.result.clone(),
            target_id: segment.target.id.clone(),
            target_key: segment.target_key.clone(),
            outcome,
            session_key: segment.session_target_key.clone(),
            scoped_session: segment.scoped_session.clone(),
            next_target,
        }
    }

    async fn record_health(
        &self,
        job: &Job,
        segment: &Segment,
        finished: &Finished,
    ) -> Result<(), ExecError> {
        let result = &finished.result;
        if result.outcome == DriverOutcome::Success {
            let base_cooldown = self.config().breaker_base_cooldown_s as i64;
            self.database()
                .record_target_success(&segment.target_key, base_cooldown, Some(&job.id))
                .await?;
            if !job.fresh {
                self.database()
                    .store_session(
                        &job.project.id,
                        &segment.scoped_session,
                        &job.agent,
                        &segment.session_target_key,
                        &result.session_id,
                    )
                    .await?;
            }
        } else if !finished.tool_started {
            // A failure after a tool ran says nothing about the health of the target.
            self.pool
                .update_target_health(result, &segment.target_key, finished.held_probe, &job.id)
                .await?;
        }
        Ok(())
    }

    fn cancelled(&self, target: &TargetConfig, target_key: &str) -> TargetExecutionResult {
        let result = cancelled_result();
        let outcome = attempt_outcome(&result, Some(target), None, None, false, &[]);
        TargetExecutionResult::bare(result, &target.id, target_key, outcome)
    }

    /// Run one attempt and return its facts. A failure of the attempt itself carries its outcome.
    async fn attempt(
        &self,
        job: &mut Job,
        segment: &Segment,
        session_id: &str,
        reason: &str,
        held_probe: bool,
    ) -> Result<Finished, ExecError> {
        let target = &segment.target;
        let run_target = invocation_target(&job.plan, target);
        let reasoning = effective_reasoning(&job.plan, target);
        job.attempts += 1;
        let number = job.attempts;
        let attach = |message: &str, tokens: &[TokenCounters], job: &Job| ExecError {
            message: message.to_owned(),
            outcome: Some(Box::new(Self::error_outcome(
                message,
                &run_target,
                job.started_at.elapsed(),
                tokens,
            ))),
        };
        let started = Instant::now();
        let attempt_id = self
            .database()
            .begin_attempt(
                &job.id,
                &target.id,
                reason,
                &reasoning,
                Some(session_id.is_empty()),
                session_id,
            )
            .await
            .map_err(|error| attach(&error.to_string(), &[], job))?;
        tracing::info!(
            event = "target.attempt_started",
            job_id = job.id.as_str(),
            target_id = target.id.as_str(),
            profile = job.plan.profile.as_str(),
            agent = job.agent.as_str(),
            attempt = number,
            reason,
            timeout_s = job.plan.selection.timeout_s,
            resumed_session = !session_id.is_empty(),
            "Target attempt started"
        );
        let streams = self
            .pool
            .drivers
            .supports_structured_streaming(target, Some(&job.cancel))
            .await;
        let started_at = monotonic_secs();
        let counters: Arc<StdMutex<Vec<TokenCounters>>> = Arc::new(StdMutex::new(Vec::new()));
        let mut result: Option<DriverResult>;
        let mut tool_started = false;
        let ask_env = self.issue_ask_env(&job.id, &job.plan, started_at, attempt_id);
        let instructions = if ask_env.is_some() {
            STEPS_INSTRUCTION
        } else {
            ""
        };
        if job.cancel.is_cancelled() {
            result = Some(cancelled_result());
        } else {
            let home = self.config().home.clone();
            let mut run_dir = home.join("runs").join(&job.id).join(number.to_string());
            if target.backend == "agy" {
                run_dir = agy_session_dir(
                    &home,
                    &job.project.id,
                    &segment.scoped_session,
                    &job.agent,
                    &segment.session_target_key,
                );
            }
            let mut env = segment.bound_env.clone();
            env.extend(ask_env.clone().unwrap_or_default());
            env.insert("REFRACT_JOB_ID".to_owned(), job.id.clone());
            let mut params = InvocationParams::new(
                job.id.clone(),
                number,
                run_target.clone(),
                if reason == Reason::Resume.as_str() {
                    RESUME_PROMPT.to_owned()
                } else {
                    job.prompt.clone()
                },
                job.cwd.clone(),
            );
            params.session_id = session_id.to_owned();
            params.timeout_s = job.plan.selection.timeout_s;
            params.cancel = job.cancel.clone();
            params.supports_streaming = streams;
            params.env = env;
            params.instructions = instructions.to_owned();
            params.run_dir = Some(run_dir.clone());
            params.reasoning = if target.backend == "agy" || reasoning.is_empty() {
                None
            } else {
                Some(reasoning.clone())
            };
            let (driver_result, tool) = self
                .invocation
                .run_target_invocation(counters.clone(), params)
                .await;
            result = Some(driver_result);
            tool_started = tool;
            let cleanup = run_dir.clone();
            let _ = tokio::task::spawn_blocking(move || remove_run_dir(&cleanup)).await;
        }
        if let Some(registry) = &self.ask_registry {
            registry.revoke_token(&job.id);
        }
        if job.cancel.is_cancelled() {
            result = Some(cancelled_result());
        }
        let recorded = self
            .record_attempt_finished(
                &job.id,
                number,
                target,
                streams,
                result.as_ref(),
                &job.cancel,
            )
            .await;
        Self::log_attempt_finished(job, target, number, started, result.as_ref());
        let tokens_now: Vec<TokenCounters> =
            counters.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Err(error) = recorded {
            return Err(attach(&error.to_string(), &tokens_now, job));
        }
        let asked = match attempt_id {
            Some(attempt_id) => self.database().attempt_asked_question(attempt_id).await?,
            None => false,
        };
        let mut result = result.unwrap_or_else(|| {
            DriverResult::new(
                DriverOutcome::RequestFatal,
                "",
                "",
                "execution_failed",
                "execution_error",
            )
        });
        if reason == Reason::Resume.as_str()
            && result.outcome == DriverOutcome::Success
            && result.session_id.is_empty()
        {
            // The driver kept the conversation but did not report its ID again. A fresh job stores this one.
            result.session_id = session_id.to_owned();
        }
        if let Some(attempt_id) = attempt_id
            && !result.session_id.is_empty()
            && result.session_id != session_id
        {
            self.database()
                .record_attempt_session(attempt_id, &result.session_id)
                .await?;
        }
        clear_cache_on_error(&target.backend, result.outcome.as_str(), &result.error);
        Ok(Finished {
            result,
            counters: tokens_now.last().cloned(),
            duration_ms: started.elapsed().as_millis() as i64,
            attempt_id,
            streams,
            tool_started,
            replay_safe: replay_safe(streams, tool_started, asked),
            held_probe,
        })
    }

    fn issue_ask_env(
        &self,
        job_id: &str,
        plan: &ExecutionPlan,
        started_at: f64,
        attempt_id: Option<i64>,
    ) -> Option<BTreeMap<String, String>> {
        let registry = self.ask_registry.as_ref()?;
        let token = registry.issue_token(job_id, plan.selection.timeout_s, started_at, attempt_id);
        let config = self.config();
        let host = match config.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" | "[::]" => "::1",
            other => other,
        };
        let netloc = if host.contains(':') {
            format!("[{host}]:{}", config.port)
        } else {
            format!("{host}:{}", config.port)
        };
        Some(BTreeMap::from([
            ("REFRACT_ASK_URL".to_owned(), format!("http://{netloc}/ask")),
            ("REFRACT_ASK_TOKEN".to_owned(), token),
            (
                "REFRACT_ASK_TIMEOUT_S".to_owned(),
                config.ask_timeout_s.to_string(),
            ),
        ]))
    }

    fn log_attempt_finished(
        job: &Job,
        target: &TargetConfig,
        number: i64,
        started: Instant,
        result: Option<&DriverResult>,
    ) {
        if let Some(result) = result {
            tracing::info!(
                event = "target.attempt_finished",
                job_id = job.id.as_str(),
                target_id = target.id.as_str(),
                agent = job.agent.as_str(),
                attempt = number,
                outcome = result.outcome.as_str(),
                error_code = result.error_code.as_str(),
                duration_ms = started.elapsed().as_millis() as u64,
                "Target attempt finished"
            );
        }
    }

    async fn record_attempt_finished(
        &self,
        job_id: &str,
        attempt: i64,
        target: &TargetConfig,
        supports_streaming: bool,
        result: Option<&DriverResult>,
        cancel: &CancelToken,
    ) -> Result<(), StoreError> {
        if !supports_streaming {
            return Ok(());
        }
        let fallback;
        let result = match result {
            Some(result) => result,
            None => {
                fallback = DriverResult::new(
                    DriverOutcome::RequestFatal,
                    "",
                    "",
                    "execution_failed",
                    "execution_error",
                );
                &fallback
            }
        };
        let status = if cancel.is_cancelled() || result.outcome == DriverOutcome::Cancelled {
            "cancelled"
        } else if result.outcome == DriverOutcome::Success {
            "succeeded"
        } else {
            "failed"
        };
        let mut data = serde_json::Map::new();
        data.insert("status".into(), json!(status));
        data.insert("outcome".into(), json!(result.outcome.as_str()));
        data.insert("error_code".into(), json!(result.error_code));
        if let Some(cost) = result.cost_usd {
            data.insert("cost_usd".into(), json!(cost));
        }
        if let Some(turns) = result.num_turns {
            data.insert("num_turns".into(), json!(turns));
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        let row = json!({
            "attempt": attempt,
            "target_id": target.id,
            "backend": target.backend,
            "kind": "attempt.finished",
            "entity_id": "",
            "parent_entity_id": "",
            "data": Value::Object(data),
            "ts": ts,
        });
        // A failure to write the stream log does not stop the run.
        if let Err(error) = self.database().append_stream(job_id, vec![row]).await {
            tracing::error!(
                event = "stream.persistence_failed",
                job_id,
                error = %error,
                "Stream persistence failed"
            );
        }
        Ok(())
    }
}

/// The token counters of an outcome, in the column form of the store.
pub fn tokens_of(outcome: &AttemptOutcome) -> Tokens {
    outcome
        .tokens
        .map_or_else(Tokens::default, |tokens| Tokens {
            context_used: tokens.context_used,
            context_window: tokens.context_window,
            input: tokens.input,
            output: tokens.output,
            cache_read: tokens.cache_read,
            cache_write: tokens.cache_write,
        })
}

#[cfg(test)]
pub(crate) mod harness {
    //! The scripted drivers and the job fixture of the runner tests.

    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::{Arc, Mutex, OnceLock, Weak};

    use indexmap::IndexMap;
    use refract_agent_cli::transport::BoxFuture;

    use super::*;
    use crate::config::{ProfileDeclaration, RetryPolicy, TargetSelection};
    use crate::models::JobView;
    use crate::runner::drivers::{AttemptRequest, ExecuteHooks};
    use crate::runner::jobs::JobOutcome;
    use crate::runner::projects::resolve_project;
    use crate::runner::submission::{SubmitRequest, submit};
    use crate::runner::{RunnerContext, RunnerOptions, run_job, run_job_with};

    pub fn transient() -> DriverResult {
        DriverResult::new(DriverOutcome::Retryable, "", "", "temporary", "rate_limit")
    }

    pub fn overflow() -> DriverResult {
        DriverResult::new(
            DriverOutcome::Retryable,
            "",
            "",
            "context length exceeded",
            "context_overflow",
        )
    }

    pub fn fatal() -> DriverResult {
        DriverResult::new(
            DriverOutcome::TargetFatal,
            "",
            "",
            "target is broken",
            "backend_failure",
        )
    }

    pub fn ok() -> DriverResult {
        DriverResult::new(DriverOutcome::Success, "sid", "done", "", "")
    }

    /// A transient failure that names the conversation to resume.
    pub fn resumable() -> DriverResult {
        DriverResult::new(
            DriverOutcome::Retryable,
            "sid-1",
            "",
            "temporary",
            "rate_limit",
        )
    }

    /// Two attempts on one target after the first one.
    pub fn retry_policy() -> RetryPolicy {
        RetryPolicy {
            attempts: 2,
            codes: vec!["rate_limit".to_owned()],
            patterns: Vec::new(),
        }
    }

    /// One scripted call: the result, and whether a tool starts or a question opens during it.
    #[derive(Clone)]
    pub struct Step {
        pub result: DriverResult,
        pub tool: bool,
        pub ask: bool,
        pub keep_open: bool,
        /// Wait for the cancel signal and then report the cancelled result.
        pub wait_cancel: bool,
        /// Wait until the semaphore is closed, after the call has signalled `started`.
        pub gate: Option<Arc<tokio::sync::Semaphore>>,
        /// Compute the result from the request instead of using `result`.
        pub respond: Option<Respond>,
        /// Report this process ID of the worker group through the spawn hook before the result.
        pub spawn_pid: Option<u32>,
        /// Stream events that the call emits before it returns.
        pub events: Vec<Value>,
    }

    pub type Respond = Arc<dyn Fn(&AttemptRequest) -> DriverResult + Send + Sync>;

    impl Step {
        pub fn new(result: DriverResult) -> Self {
            Self {
                result,
                tool: false,
                ask: false,
                keep_open: false,
                wait_cancel: false,
                gate: None,
                respond: None,
                spawn_pid: None,
                events: Vec::new(),
            }
        }

        /// A call that emits `events` and then returns `result`.
        pub fn emitting(result: DriverResult, events: Vec<Value>) -> Self {
            Self {
                events,
                ..Self::new(result)
            }
        }

        /// A call that stays inside the driver until `gate` is closed.
        pub fn gated(result: DriverResult, gate: &Arc<tokio::sync::Semaphore>) -> Self {
            Self {
                gate: Some(gate.clone()),
                ..Self::new(result)
            }
        }

        pub fn waiting() -> Self {
            Self {
                wait_cancel: true,
                ..Self::new(ok())
            }
        }

        pub fn tool(result: DriverResult) -> Self {
            Self {
                tool: true,
                ..Self::new(result)
            }
        }
    }

    impl From<DriverResult> for Step {
        fn from(result: DriverResult) -> Self {
            Step::new(result)
        }
    }

    /// What one call of the driver saw.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Seen {
        pub target: String,
        pub model: String,
        pub reasoning: Option<String>,
    }

    type AfterExecute = Arc<dyn Fn(&TargetConfig) -> BoxFuture<'static, ()> + Send + Sync>;

    /// Each call pops the next step. Calls past the script succeed.
    #[derive(Default)]
    pub struct ScriptedDrivers {
        steps: Mutex<VecDeque<Step>>,
        pub calls: Mutex<Vec<(String, String)>>,
        pub prompts: Mutex<Vec<String>>,
        /// The question states of the job at the start of each call, in the order of the questions.
        pub question_states: Mutex<Vec<Vec<String>>>,
        pub seen: Mutex<Vec<Seen>>,
        /// The count of running attempts of the target at the start of each call.
        pub active: Mutex<Vec<u64>>,
        pub job_ids: Mutex<Vec<String>>,
        /// The instructions of each call.
        pub instructions: Mutex<Vec<String>>,
        /// The environment of each call.
        pub envs: Mutex<Vec<std::collections::BTreeMap<String, String>>>,
        /// The run folder of each call.
        pub run_dirs: Mutex<Vec<Option<std::path::PathBuf>>>,
        /// The target that each call got.
        pub targets: Mutex<Vec<TargetConfig>>,
        /// Signals each call after its checks, before it waits for a cancel.
        pub started: tokio::sync::Notify,
        probe_fails: Vec<String>,
        database: OnceLock<Arc<Database>>,
        executor: OnceLock<Weak<TargetExecutor>>,
        after: Mutex<Option<AfterExecute>>,
    }

    impl ScriptedDrivers {
        pub fn new(steps: Vec<Step>) -> Arc<Self> {
            Self::with_probe_fails(steps, &[])
        }

        pub fn of(results: Vec<DriverResult>) -> Arc<Self> {
            Self::new(results.into_iter().map(Step::new).collect())
        }

        pub fn with_probe_fails(steps: Vec<Step>, probe_fails: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                steps: Mutex::new(steps.into()),
                probe_fails: probe_fails.iter().map(|id| (*id).to_owned()).collect(),
                ..Self::default()
            })
        }

        /// Run `hook` after each call returns its result, before the attempt loop sees it.
        pub fn set_after(&self, hook: AfterExecute) {
            *self.after.lock().unwrap() = Some(hook);
        }

        pub fn calls(&self) -> Vec<(String, String)> {
            self.calls.lock().unwrap().clone()
        }

        pub fn call(&self, index: usize) -> (String, String) {
            self.calls.lock().unwrap()[index].clone()
        }

        pub fn call_targets(&self) -> Vec<String> {
            self.calls().into_iter().map(|(target, _)| target).collect()
        }

        pub fn prompts(&self) -> Vec<String> {
            self.prompts.lock().unwrap().clone()
        }
    }

    impl Drivers for ScriptedDrivers {
        fn available(&self, _target: &TargetConfig) -> bool {
            true
        }

        fn supports_structured_streaming<'a>(
            &'a self,
            target: &'a TargetConfig,
            _cancel: Option<&'a CancelToken>,
        ) -> BoxFuture<'a, bool> {
            let streams = !self.probe_fails.contains(&target.id);
            Box::pin(async move { streams })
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
                let database = self.database.get().expect("an attached database").clone();
                self.calls
                    .lock()
                    .unwrap()
                    .push((target.id.clone(), request.session_id.clone()));
                self.prompts.lock().unwrap().push(request.prompt.clone());
                self.envs.lock().unwrap().push(request.env.clone());
                self.instructions
                    .lock()
                    .unwrap()
                    .push(request.instructions.clone());
                self.job_ids.lock().unwrap().push(job_id.clone());
                self.run_dirs.lock().unwrap().push(request.run_dir.clone());
                self.targets.lock().unwrap().push(target.clone());
                self.seen.lock().unwrap().push(Seen {
                    target: target.id.clone(),
                    model: target.model.clone(),
                    reasoning: request.reasoning.clone(),
                });
                if let Some(executor) = self.executor.get().and_then(Weak::upgrade) {
                    self.active
                        .lock()
                        .unwrap()
                        .push(executor.pool.target_active(&target.id));
                }
                let question_job = job_id.clone();
                let states: Vec<String> = database
                    .read(move |conn| {
                        let mut statement =
                            conn.prepare("SELECT state FROM questions WHERE job_id=? ORDER BY id")?;
                        statement
                            .query_map([question_job], |row| row.get(0))?
                            .collect()
                    })
                    .await
                    .unwrap();
                self.question_states.lock().unwrap().push(states);
                let step = self
                    .steps
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| Step::new(ok()));
                if let (Some(pid), Some(on_spawn)) = (step.spawn_pid, hooks.on_spawn) {
                    on_spawn(pid).await;
                }
                if step.tool
                    && let Some(on_event) = &hooks.on_event
                {
                    on_event(
                        json!({"kind": "tool.started", "entity_id": "", "data": {"tool_name": "bash"}}),
                    )
                    .await;
                }
                if let Some(on_event) = &hooks.on_event {
                    for event in &step.events {
                        on_event(event.clone()).await;
                    }
                }
                if step.ask {
                    let question = database
                        .ask_question(&job_id, "Proceed?")
                        .await
                        .unwrap()
                        .expect("no open question");
                    if !step.keep_open {
                        database
                            .answer_question(question, "yes", "coordinator")
                            .await
                            .unwrap();
                    }
                }
                self.started.notify_one();
                if step.wait_cancel {
                    hooks.cancel.cancelled().await;
                    return cancelled_result();
                }
                if let Some(gate) = &step.gate {
                    // A closed semaphore is an open gate.
                    let _ = gate.acquire().await;
                }
                let after = self.after.lock().unwrap().clone();
                if let Some(after) = after {
                    after(target).await;
                }
                step.respond
                    .as_ref()
                    .map_or_else(|| step.result.clone(), |respond| respond(&request))
            })
        }
    }

    /// A target of the claude backend with a retry policy that matches nothing.
    pub fn target(id: &str) -> TargetConfig {
        TargetConfig::new(id, "claude")
    }

    pub fn target_with(id: &str, backend: &str) -> TargetConfig {
        TargetConfig::new(id, backend)
    }

    pub fn target_retry(id: &str) -> TargetConfig {
        let mut target = target(id);
        target.retry = retry_policy();
        target
    }

    /// Every agent of the profile `balanced` maps to `selection`.
    pub fn set_selection(config: &mut Config, selection: TargetSelection) {
        let agents = ["worker", "review", "advise", "general"]
            .into_iter()
            .map(|name| (name, selection.clone()))
            .collect();
        set_agent_selections(config, agents);
    }

    /// The profile `balanced` maps each listed agent to its selection.
    pub fn set_agent_selections(config: &mut Config, selections: Vec<(&str, TargetSelection)>) {
        let agents: IndexMap<String, TargetSelection> = selections
            .into_iter()
            .map(|(name, selection)| (name.to_owned(), selection))
            .collect();
        config.profiles = IndexMap::from([("balanced".to_owned(), agents.clone())]);
        config.profile_declarations = IndexMap::from([(
            "balanced".to_owned(),
            ProfileDeclaration {
                extends: None,
                agents,
            },
        )]);
    }

    /// A configuration whose profile `balanced` lists `targets` in order for every agent.
    pub fn config_for(home: &Path, targets: Vec<TargetConfig>) -> Config {
        let selection = TargetSelection::new(targets.iter().map(|t| t.id.clone()).collect());
        let mut config = Config::new(home);
        config.max_jobs = 2;
        config.default_profile = "balanced".to_owned();
        config.targets = targets;
        set_selection(&mut config, selection);
        config
    }

    /// The attempt of a job: reason, target, state, failure kind, and replay safety.
    pub type AttemptRow = (String, String, String, Option<String>, Option<i64>);

    pub struct Ran {
        pub job_id: String,
        pub job: JobView,
        pub outcome: JobOutcome,
        pub rows: Vec<AttemptRow>,
    }

    impl Ran {
        pub fn state(&self) -> String {
            self.job.state.to_string()
        }

        /// The reason and the target of each attempt.
        pub fn steps(&self) -> Vec<(String, String)> {
            self.rows
                .iter()
                .map(|row| (row.0.clone(), row.1.clone()))
                .collect()
        }

        pub fn reasons(&self) -> Vec<String> {
            self.rows.iter().map(|row| row.0.clone()).collect()
        }
    }

    pub fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    pub fn triples(items: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
        items
            .iter()
            .map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned()))
            .collect()
    }

    /// One database, one project, and the runner context over a scripted driver.
    pub struct Fixture {
        pub ctx: RunnerContext,
        pub project: ProjectView,
        pub config: Config,
        pub dir: tempfile::TempDir,
    }

    impl Fixture {
        pub async fn new(drivers: Arc<ScriptedDrivers>, targets: Vec<TargetConfig>) -> Self {
            Self::build(
                drivers,
                |home| config_for(home, targets),
                RunnerOptions::default(),
            )
            .await
        }

        pub async fn build(
            drivers: Arc<ScriptedDrivers>,
            config: impl FnOnce(&Path) -> Config,
            options: RunnerOptions,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let config = config(&dir.path().join("home"));
            std::fs::create_dir_all(&config.home).unwrap();
            let database = Arc::new(Database::open(&config.database_path()).unwrap());
            let repository = dir.path().join("repo");
            std::fs::create_dir_all(&repository).unwrap();
            let project = resolve_project(&database, &config, &repository.to_string_lossy())
                .await
                .unwrap();
            let ctx =
                RunnerContext::new(config.clone(), database.clone(), drivers.clone(), options);
            drivers.database.set(database).ok();
            drivers.executor.set(Arc::downgrade(&ctx.executor)).ok();
            Self {
                ctx,
                project,
                config,
                dir,
            }
        }

        pub fn database(&self) -> &Arc<Database> {
            &self.ctx.database
        }

        pub fn request(&self) -> SubmitRequest {
            SubmitRequest::new(self.project.id.clone(), "worker", "prompt")
        }

        pub fn session_request(&self, session: &str) -> SubmitRequest {
            SubmitRequest {
                session: session.to_owned(),
                ..self.request()
            }
        }

        /// Submit the request and run its job to the end.
        pub async fn run(&self, request: SubmitRequest) -> Ran {
            let record = submit(&self.ctx, request).await.unwrap();
            let job_id = record["id"].as_str().unwrap().to_owned();
            let outcome = run_job(&self.ctx, &job_id).await;
            self.ran(job_id, outcome).await
        }

        pub async fn go(&self) -> Ran {
            self.run(self.request()).await
        }

        pub async fn ran(&self, job_id: String, outcome: JobOutcome) -> Ran {
            let job = self.database().job(&job_id).await.unwrap().unwrap();
            let rows = attempt_rows(self.database(), &job_id).await;
            Ran {
                job_id,
                job,
                outcome,
                rows,
            }
        }

        /// Submit a request and return the ID of its queued job.
        pub async fn submit_job(&self, request: SubmitRequest) -> String {
            let record = submit(&self.ctx, request).await.unwrap();
            record["id"].as_str().unwrap().to_owned()
        }

        /// Run a submitted job in its own task.
        pub fn spawn_job(
            self: &Arc<Self>,
            job_id: &str,
            cancel: &CancelToken,
        ) -> tokio::task::JoinHandle<JobOutcome> {
            let (fixture, job_id, cancel) = (self.clone(), job_id.to_owned(), cancel.clone());
            tokio::spawn(async move { run_job_with(&fixture.ctx, &job_id, &cancel).await })
        }

        /// Store the backend session of the first target for the session `s` and agent `worker`.
        pub async fn store_session(&self, session: &str, backend_session_id: &str) {
            let key = target_execution_key(&self.config.targets[0]);
            self.database()
                .store_session(
                    &self.project.id,
                    session,
                    "worker",
                    &key,
                    backend_session_id,
                )
                .await
                .unwrap();
        }

        /// Open the circuit of a target for a long time.
        pub async fn open_circuit(&self, target: &TargetConfig) {
            open_circuit(self.database(), target).await;
        }
    }

    pub async fn open_circuit(database: &Arc<Database>, target: &TargetConfig) {
        let key = target_execution_key(target);
        database
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, circuit_open_until, cooldown_s) VALUES (?, '2999-01-01T00:00:00+00:00', 60) ON CONFLICT(target_id) DO UPDATE SET circuit_open_until = excluded.circuit_open_until",
                    [key],
                )
            })
            .await
            .unwrap();
    }

    pub async fn attempt_rows(database: &Arc<Database>, job_id: &str) -> Vec<AttemptRow> {
        let job_id = job_id.to_owned();
        database
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT reason, target, state, failure_kind, replay_safe FROM attempts WHERE job_id=? ORDER BY seq",
                )?;
                statement
                    .query_map([job_id], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    })?
                    .collect()
            })
            .await
            .unwrap()
    }

    /// One column of the attempts of a job, in order.
    pub async fn attempt_column<T: rusqlite::types::FromSql + Send + 'static>(
        database: &Arc<Database>,
        job_id: &str,
        column: &'static str,
    ) -> Vec<T> {
        let job_id = job_id.to_owned();
        database
            .read(move |conn| {
                let mut statement = conn.prepare(&format!(
                    "SELECT {column} FROM attempts WHERE job_id=? ORDER BY seq"
                ))?;
                statement.query_map([job_id], |row| row.get(0))?.collect()
            })
            .await
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::harness::*;
    use super::*;
    use crate::config::{RetryPolicy, TargetSelection};
    use crate::runner::replay::RESUME_PROMPT;
    use crate::runner::submission::{SubmitRequest, submit};
    use crate::runner::{RunnerOptions, run_job, run_job_with};

    fn s(text: &str) -> String {
        text.to_owned()
    }

    fn ids(targets: &[TargetConfig]) -> Vec<String> {
        targets.iter().map(|target| target.id.clone()).collect()
    }

    fn quota_full() -> Value {
        json!({
            "id": "codex", "label": "Codex", "status": "ok", "stale": false, "fetched_at": null, "hint": "",
            "windows": [{"id": "5h", "label": "5h", "used_percent": 99, "window_minutes": 300, "resets_at": null}],
        })
    }

    fn quota_disabled() -> Value {
        json!({
            "id": "x", "label": "X", "status": "disabled", "stale": false, "fetched_at": null, "hint": "",
            "windows": [],
        })
    }

    /// A reader with a full `codex` reading and no reading for any other provider.
    fn gate_codex() -> QuotaReader {
        Arc::new(|provider| {
            Ok(if provider == "codex" {
                quota_full()
            } else {
                quota_disabled()
            })
        })
    }

    async fn gated(
        drivers: Arc<ScriptedDrivers>,
        targets: Vec<TargetConfig>,
        reader: QuotaReader,
    ) -> Fixture {
        let options = RunnerOptions {
            quota_reader: Some(reader),
            ..RunnerOptions::default()
        };
        Fixture::build(drivers, |home| config_for(home, targets), options).await
    }

    async fn with_strategy(
        drivers: Arc<ScriptedDrivers>,
        targets: Vec<TargetConfig>,
        strategy: &str,
    ) -> Fixture {
        let strategy = strategy.to_owned();
        Fixture::build(
            drivers,
            move |home| {
                let mut config = config_for(home, targets.clone());
                let selection = TargetSelection {
                    strategy,
                    ..TargetSelection::new(ids(&targets))
                };
                set_selection(&mut config, selection);
                config
            },
            RunnerOptions::default(),
        )
        .await
    }

    fn state_rows(ran: &Ran) -> Vec<(String, String, String)> {
        ran.rows
            .iter()
            .map(|row| (row.0.clone(), row.1.clone(), row.2.clone()))
            .collect()
    }

    fn kind_rows(ran: &Ran) -> Vec<(String, Option<String>)> {
        ran.rows
            .iter()
            .map(|row| (row.0.clone(), row.3.clone()))
            .collect()
    }

    async fn make_b_sticky(fixture: &Fixture) {
        crate::store::sessions::set_sticky_target(
            fixture.database(),
            &fixture.project.id,
            "s",
            "worker",
            "b",
        )
        .await
        .unwrap();
    }

    async fn new_sessions(fixture: &Fixture, ran: &Ran) -> Vec<Option<i64>> {
        attempt_column(fixture.database(), &ran.job_id, "new_session").await
    }

    async fn attempt_sessions(fixture: &Fixture, ran: &Ran) -> Vec<Option<String>> {
        attempt_column(fixture.database(), &ran.job_id, "backend_session_id").await
    }

    // The rows of the DESIGN.md attempt table.

    #[tokio::test]
    async fn row1_success_finishes_with_one_initial_attempt() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![ok()]), vec![target("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            ran.rows,
            vec![(s("initial"), s("a"), s("succeeded"), None, Some(1))]
        );
    }

    #[tokio::test]
    async fn row2_retry_codes_match_runs_same_target_again() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target_retry("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            state_rows(&ran),
            triples(&[("initial", "a", "failed"), ("retry", "a", "succeeded")])
        );
    }

    #[tokio::test]
    async fn row2_retry_stops_when_attempts_are_exhausted() {
        let drivers = ScriptedDrivers::of(vec![transient(), transient(), transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target_retry("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.reasons(), ["initial", "retry", "retry"]);
    }

    #[tokio::test]
    async fn row2_empty_retry_policy_matches_nothing() {
        let mut a = target("a");
        a.retry = RetryPolicy {
            attempts: 2,
            codes: Vec::new(),
            patterns: Vec::new(),
        };
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![a, target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("fallback", "b")]));
    }

    #[tokio::test]
    async fn row3_context_overflow_starts_fresh_session() {
        let drivers = ScriptedDrivers::of(vec![overflow(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;
        fixture.store_session("s", "old").await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            kind_rows(&ran),
            vec![
                (s("initial"), Some(s("context_overflow"))),
                (s("fresh_session"), None)
            ]
        );
        assert_eq!(drivers.calls(), pairs(&[("a", "old"), ("a", "")]));
    }

    #[tokio::test]
    async fn row3_at_most_one_fresh_session_per_job() {
        let drivers = ScriptedDrivers::of(vec![overflow(), overflow(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(
            ran.steps(),
            pairs(&[("initial", "a"), ("fresh_session", "a")])
        );
    }

    #[tokio::test]
    async fn row4_transient_falls_back_to_next_target() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            state_rows(&ran),
            triples(&[("initial", "a", "failed"), ("fallback", "b", "succeeded")])
        );
        assert_eq!(
            kind_rows(&ran),
            vec![(s("initial"), Some(s("transient"))), (s("fallback"), None)]
        );
    }

    #[tokio::test]
    async fn row4_target_fatal_falls_back_to_next_target() {
        let drivers = ScriptedDrivers::of(vec![fatal(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(
            kind_rows(&ran),
            vec![
                (s("initial"), Some(s("target_fatal"))),
                (s("fallback"), None)
            ]
        );
        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("fallback", "b")]));
    }

    #[tokio::test]
    async fn row4_fallback_skips_open_circuit_target() {
        let (a, b, c) = (target("a"), target("b"), target("c"));
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![a, b.clone(), c]).await;
        fixture.open_circuit(&b).await;

        let ran = fixture.go().await;

        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("fallback", "c")]));
    }

    #[tokio::test]
    async fn row4_never_revisits_a_failed_target() {
        let drivers = ScriptedDrivers::of(vec![transient(), transient(), transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("fallback", "b")]));
    }

    #[tokio::test]
    async fn fresh_session_then_fallback_on_the_same_job() {
        let drivers = ScriptedDrivers::of(vec![overflow(), transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            ran.steps(),
            pairs(&[("initial", "a"), ("fresh_session", "a"), ("fallback", "b")])
        );
    }

    #[tokio::test]
    async fn row5_failure_with_no_recovery_reports_next_target() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(transient())]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.job.result.failure_kind.as_deref(), Some("transient"));
        assert_eq!(ran.rows.len(), 1);
        assert_eq!(ran.job.result.next_target.as_deref(), Some("b"));
    }

    #[tokio::test]
    async fn row5_no_next_target_when_none_remains() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(transient())]);
        let fixture = Fixture::new(drivers, vec![target("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.job.result.next_target, None);
    }

    #[tokio::test]
    async fn row5_next_target_follows_the_sticky_routing_order() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(transient())]);
        let fixture = Fixture::new(drivers, vec![target("a"), target("b")]).await;
        make_b_sticky(&fixture).await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.steps(), pairs(&[("initial", "b")]));
        assert_eq!(ran.job.result.next_target.as_deref(), Some("a"));
    }

    // failure_kind values that no row of the table above shows.

    #[tokio::test]
    async fn request_fatal_ends_the_job_without_a_retry_or_a_fallback() {
        let request_fatal = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "bad request",
            "invalid",
        );
        let drivers = ScriptedDrivers::of(vec![request_fatal, ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a"), target("b")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(
            ran.job.result.failure_kind.as_deref(),
            Some("request_fatal")
        );
        assert_eq!(ran.steps(), pairs(&[("initial", "a")]));
        assert_eq!(drivers.call_targets(), ["a"]);
    }

    #[tokio::test]
    async fn an_environment_failure_is_request_fatal_and_leaves_the_health_of_the_target_alone() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let mut a = target("primary");
        a.env.insert(s("BROKEN"), s("value"));
        a.retry = RetryPolicy {
            attempts: 3,
            codes: Vec::new(),
            patterns: Vec::new(),
        };
        let key = target_execution_key(&a);
        let resolver: EnvResolver = Arc::new(|_project, _target| {
            Err("Environment value MISSING_SYNTHETIC_SECRET is invalid".to_owned())
        });
        let options = RunnerOptions {
            environment_resolver: Some(resolver),
            ..RunnerOptions::default()
        };
        let fixture =
            Fixture::build(drivers.clone(), |home| config_for(home, vec![a]), options).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert!(drivers.calls().is_empty());
        assert_eq!(
            ran.job.result.failure_kind.as_deref(),
            Some("request_fatal")
        );
        assert!(
            !format!("{:?}", ran.job.result).contains("MISSING_SYNTHETIC_SECRET"),
            "{:?}",
            ran.job.result
        );
        let health = fixture.database().target_health(&key).await.unwrap();
        assert_eq!(health.consecutive_failures, 0);
    }

    #[tokio::test]
    async fn every_open_circuit_ends_the_job_as_circuit_open_without_a_call() {
        let (a, b) = (target("a"), target("b"));
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![a.clone(), b.clone()]).await;
        for target in [&a, &b] {
            let key = target_execution_key(target);
            fixture
                .database()
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s) VALUES (?, 2, '2999-01-01T00:00:00+00:00', 60)",
                        [key],
                    )
                })
                .await
                .unwrap();
        }
        let plan =
            crate::runner::planning::resolve_execution_plan("worker", &fixture.config, "balanced")
                .unwrap();
        let plan_json = crate::runner::planning::dumps_unicode(
            &crate::runner::planning::execution_plan_data(&plan),
        );
        fixture
            .database()
            .create_job(crate::store::jobs::NewJob {
                job_id: s("dispatch-all-open"),
                project_id: fixture.project.id.clone(),
                agent: s("worker"),
                profile: s("balanced"),
                prompt: s("blocked"),
                plan_json,
                session: s("worker"),
                ..crate::store::jobs::NewJob::default()
            })
            .await
            .unwrap();

        let outcome = run_job(&fixture.ctx, "dispatch-all-open").await;
        let ran = fixture.ran(s("dispatch-all-open"), outcome).await;

        assert!(drivers.calls().is_empty());
        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.job.result.failure_kind.as_deref(), Some("circuit_open"));
        assert_eq!(ran.job.result.duration_ms, None);
        for target in [&a, &b] {
            let health = fixture
                .database()
                .target_health(&target_execution_key(target))
                .await
                .unwrap();
            assert_eq!(health.consecutive_failures, 2);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_during_an_attempt_commits_the_job_as_cancelled_with_the_target_model() {
        let drivers = ScriptedDrivers::new(vec![Step::waiting()]);
        let mut primary = target_with("primary", "codex");
        primary.model = s("cancel-model");
        let fixture = Arc::new(Fixture::new(drivers.clone(), vec![primary]).await);
        let record = submit(
            &fixture.ctx,
            SubmitRequest::new(fixture.project.id.clone(), "advise", "cancel me"),
        )
        .await
        .unwrap();
        let job_id = record["id"].as_str().unwrap().to_owned();
        let cancel = CancelToken::new();
        let running = {
            let (fixture, job_id, cancel) = (fixture.clone(), job_id.clone(), cancel.clone());
            tokio::spawn(async move { run_job_with(&fixture.ctx, &job_id, &cancel).await })
        };
        tokio::time::timeout(Duration::from_secs(10), drivers.started.notified())
            .await
            .expect("the attempt never started");

        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("the job did not stop")
            .unwrap();

        let ran = fixture.ran(job_id, outcome).await;
        assert_eq!(ran.state(), "cancelled");
        assert_eq!(ran.job.result.failure_kind.as_deref(), Some("cancelled"));
        assert_eq!(ran.job.result.model.as_deref(), Some("cancel-model"));
        assert!(ran.job.result.duration_ms.is_some());
    }

    // The loop invariants.

    #[tokio::test]
    async fn each_attempt_releases_target_capacity_before_the_next() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target_retry("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(*drivers.active.lock().unwrap(), [1, 1]);
        assert_eq!(fixture.ctx.executor.pool.target_active("a"), 0);
    }

    #[tokio::test]
    async fn reasoning_override_reaches_every_attempt_through_retry_fresh_session_and_fallback() {
        let mut a = TargetConfig::new("a", "claude");
        a.reasoning = s("low");
        a.retry = RetryPolicy {
            attempts: 1,
            codes: vec![s("rate_limit")],
            patterns: Vec::new(),
        };
        let mut b = TargetConfig::new("b", "codex");
        b.reasoning = s("medium");
        let key_before = target_execution_key(&a);
        let drivers = ScriptedDrivers::of(vec![transient(), overflow(), transient(), ok()]);
        let fixture = Fixture::build(
            drivers.clone(),
            |home| {
                let mut config = config_for(home, vec![a.clone(), b]);
                let selection = TargetSelection {
                    reasoning: s("max"),
                    ..TargetSelection::new(vec![s("a"), s("b")])
                };
                set_selection(&mut config, selection);
                config
            },
            RunnerOptions::default(),
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        let seen: Vec<(String, Option<String>)> = drivers
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|seen| (seen.target.clone(), seen.reasoning.clone()))
            .collect();
        let max = |id: &str| (s(id), Some(s("max")));
        assert_eq!(seen, [max("a"), max("a"), max("a"), max("b")]);
        assert_eq!(ran.job.reasoning, "max");
        assert_eq!(
            ran.steps(),
            pairs(&[
                ("initial", "a"),
                ("retry", "a"),
                ("fresh_session", "a"),
                ("fallback", "b")
            ])
        );
        let levels: Vec<Option<String>> =
            attempt_column(fixture.database(), &ran.job_id, "reasoning").await;
        assert_eq!(levels, vec![Some(s("max")); 4]);
        // The circuit and session key depend only on the target, never on the selection override.
        let record = fixture
            .database()
            .job_record(&ran.job_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            record["plan_json"]
                .as_str()
                .unwrap()
                .contains("\"reasoning\": \"low\"")
        );
        let mut same_target = a.clone();
        same_target.retry = retry_policy();
        assert_eq!(target_execution_key(&same_target), key_before);
    }

    #[tokio::test]
    async fn attempt_records_target_reasoning_without_override_and_empty_for_unleveled_agy() {
        let mut claude = TargetConfig::new("c1", "claude");
        claude.reasoning = s("medium");
        let mut agy = TargetConfig::new("a1", "agy");
        agy.model = s("Gemini 4 Argon (High)");
        let drivers = ScriptedDrivers::of(vec![ok(), ok()]);
        let fixture = Fixture::build(
            drivers.clone(),
            |home| {
                let mut config = config_for(home, vec![claude, agy]);
                set_agent_selections(
                    &mut config,
                    vec![
                        ("worker", TargetSelection::new(vec![s("c1")])),
                        ("advise", TargetSelection::new(vec![s("a1")])),
                    ],
                );
                config
            },
            RunnerOptions::default(),
        )
        .await;

        let claude_ran = fixture.go().await;
        let agy_ran = fixture
            .run(SubmitRequest {
                agent: s("advise"),
                ..fixture.request()
            })
            .await;

        let claude_levels: Vec<Option<String>> =
            attempt_column(fixture.database(), &claude_ran.job_id, "reasoning").await;
        assert_eq!(claude_levels, vec![Some(s("medium"))]);
        assert_eq!(claude_ran.job.reasoning, "");
        let agy_levels: Vec<Option<String>> =
            attempt_column(fixture.database(), &agy_ran.job_id, "reasoning").await;
        assert_eq!(agy_levels, vec![Some(String::new())]);
        assert_eq!(agy_ran.job.reasoning, "");
        let seen = drivers.seen.lock().unwrap().clone();
        assert_eq!(
            seen[0],
            Seen {
                target: s("c1"),
                model: String::new(),
                reasoning: Some(s("medium"))
            }
        );
        assert_eq!(
            seen[1],
            Seen {
                target: s("a1"),
                model: s("Gemini 4 Argon (High)"),
                reasoning: None
            }
        );
    }

    #[tokio::test]
    async fn from_job_copies_legacy_plan_without_selection_reasoning_and_allows_empty_string_override()
     {
        let mut target_a = TargetConfig::new("a", "claude");
        target_a.reasoning = s("low");
        let drivers = ScriptedDrivers::of(vec![ok(), ok(), ok()]);
        let fixture = Fixture::build(
            drivers,
            |home| {
                let mut config = config_for(home, vec![target_a]);
                set_agent_selections(
                    &mut config,
                    vec![(
                        "worker",
                        TargetSelection {
                            reasoning: s("high"),
                            ..TargetSelection::new(vec![s("a")])
                        },
                    )],
                );
                config
            },
            RunnerOptions::default(),
        )
        .await;
        // The first job has no override, so its profile level "high" is the stored selection level.
        let first = fixture.go().await;
        assert_eq!(first.state(), "succeeded");
        // Simulate a legacy plan without `selection.reasoning`.
        let record = fixture
            .database()
            .job_record(&first.job_id)
            .await
            .unwrap()
            .unwrap();
        let mut raw_plan: Value =
            serde_json::from_str(record["plan_json"].as_str().unwrap()).unwrap();
        raw_plan["selection"]
            .as_object_mut()
            .unwrap()
            .remove("reasoning");
        let (legacy, first_id) = (raw_plan.to_string(), first.job_id.clone());
        fixture
            .database()
            .write(move |tx| {
                tx.execute("UPDATE jobs SET plan_json=? WHERE id=?", [legacy, first_id])
            })
            .await
            .unwrap();

        let copy = |reasoning: Option<&str>, from: &str| SubmitRequest {
            project_id: fixture.project.id.clone(),
            from_job: from.to_owned(),
            target: s("a"),
            copy_reasoning: reasoning.map(str::to_owned),
            ..SubmitRequest::default()
        };
        let copied = fixture.run(copy(None, &first.job_id)).await;

        assert_eq!(copied.state(), "succeeded");
        let levels: Vec<Option<String>> =
            attempt_column(fixture.database(), &copied.job_id, "reasoning").await;
        assert_eq!(levels, vec![Some(s("low"))]);
        assert_eq!(copied.job.reasoning, "");
        // An explicit empty override replaces a non-empty source override with no override.
        let second_request = SubmitRequest {
            reasoning: s("high"),
            ..fixture.request()
        };
        let second = fixture.run(second_request).await;
        assert_eq!(second.job.reasoning, "high");
        let cleared = fixture.run(copy(Some(""), &second.job_id)).await;
        assert_eq!(cleared.job.reasoning, "");
        let levels: Vec<Option<String>> =
            attempt_column(fixture.database(), &cleared.job_id, "reasoning").await;
        assert_eq!(levels, vec![Some(s("low"))]);
    }

    fn pair(first: &str, second: &str) -> (String, String) {
        (s(first), s(second))
    }

    fn resumable_with_tool(tool: bool) -> Step {
        Step {
            tool,
            ..Step::new(resumable())
        }
    }

    /// `initial` fails replay safe, `retry` runs a tool and fails with a session ID, then the `resume` runs.
    fn resume_after_retry(
        resume_tool: bool,
        resume: DriverResult,
    ) -> (Arc<ScriptedDrivers>, Vec<TargetConfig>) {
        let steps = vec![
            Step::new(transient()),
            Step::tool(resumable()),
            Step {
                tool: resume_tool,
                ..Step::new(resume)
            },
            Step::new(ok()),
        ];
        (ScriptedDrivers::new(steps), vec![target_retry("a")])
    }

    /// `initial` on a fails replay safe, `fallback` on b runs a tool and fails with a session ID, then the `resume` runs.
    fn resume_after_fallback(
        resume_tool: bool,
        resume: DriverResult,
    ) -> (Arc<ScriptedDrivers>, Vec<TargetConfig>) {
        let steps = vec![
            Step::new(transient()),
            Step::tool(resumable()),
            Step {
                tool: resume_tool,
                ..Step::new(resume)
            },
            Step::new(ok()),
        ];
        (ScriptedDrivers::new(steps), vec![target("a"), target("b")])
    }

    // Quota gated routing.

    #[tokio::test]
    async fn a_gated_provider_starts_the_job_on_the_next_target() {
        let targets = vec![target_with("a", "codex"), target("b")];
        let fixture = gated(ScriptedDrivers::of(vec![ok()]), targets, gate_codex()).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "b")]));
    }

    #[tokio::test]
    async fn fallback_follows_the_gated_routing_order() {
        let targets = vec![target_with("a", "codex"), target("b"), target("c")];
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = gated(drivers, targets, gate_codex()).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "b"), ("fallback", "c")]));
    }

    #[tokio::test]
    async fn next_target_follows_the_gated_routing_order() {
        let targets = vec![target_with("a", "codex"), target("b"), target("c")];
        let drivers = ScriptedDrivers::new(vec![Step::tool(transient())]);
        let fixture = gated(drivers, targets, gate_codex()).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.steps(), pairs(&[("initial", "b")]));
        assert_eq!(ran.job.result.next_target.as_deref(), Some("c"));
    }

    #[tokio::test]
    async fn round_robin_rotates_the_start_and_the_fallback_across_jobs_and_a_config_refresh() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok(), transient(), ok()]);
        let targets = vec![target("a"), target("b"), target("c")];
        let fixture = with_strategy(drivers, targets, "round-robin").await;

        let first = fixture.go().await;
        assert_eq!(first.steps(), pairs(&[("initial", "a"), ("fallback", "b")]));
        fixture
            .ctx
            .executor
            .pool
            .refresh_configuration(Arc::new(fixture.config.clone()));
        let second = fixture
            .run(SubmitRequest {
                prompt: s("again"),
                fresh: true,
                ..fixture.request()
            })
            .await;

        assert_eq!(
            second.steps(),
            pairs(&[("initial", "b"), ("fallback", "c")])
        );
    }

    #[tokio::test]
    async fn round_robin_job_with_a_sticky_target_falls_back_in_sticky_first_order() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let targets = vec![target("a"), target("b"), target("c")];
        let fixture = with_strategy(drivers, targets, "round-robin").await;
        make_b_sticky(&fixture).await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.steps(), pairs(&[("initial", "b"), ("fallback", "a")]));
        assert_eq!(ran.state(), "succeeded");
    }

    #[tokio::test]
    async fn least_active_executor_routes_using_current_attempt_counts() {
        let mut a = target("a");
        a.max_concurrency = 2;
        let fixture = with_strategy(
            ScriptedDrivers::of(vec![ok()]),
            vec![a, target("b")],
            "least-active",
        )
        .await;
        fixture.ctx.executor.pool.set_target_active("a", 1);

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "b")]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_while_the_quota_is_read_returns_the_cancelled_result_before_any_attempt() {
        let (started, release) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let reader: QuotaReader = {
            let (started, release) = (started.clone(), release.clone());
            Arc::new(move |_provider| {
                started.store(true, Ordering::SeqCst);
                let begun = Instant::now();
                while !release.load(Ordering::SeqCst) && begun.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(quota_disabled())
            })
        };
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let targets = vec![target_with("a", "codex"), target("b")];
        let fixture = Arc::new(gated(drivers.clone(), targets, reader).await);
        let record = submit(&fixture.ctx, fixture.request()).await.unwrap();
        let job_id = record["id"].as_str().unwrap().to_owned();
        let cancel = CancelToken::new();
        let running = {
            let (fixture, job_id, cancel) = (fixture.clone(), job_id.clone(), cancel.clone());
            tokio::spawn(async move { run_job_with(&fixture.ctx, &job_id, &cancel).await })
        };
        let begun = Instant::now();
        while !started.load(Ordering::SeqCst) {
            assert!(
                begun.elapsed() < Duration::from_secs(2),
                "the quota read never started"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(2), running)
            .await
            .expect("the cancel did not stop the job")
            .unwrap();
        release.store(true, Ordering::SeqCst);

        let ran = fixture.ran(job_id, outcome).await;
        assert_eq!(ran.state(), "cancelled");
        assert!(ran.rows.is_empty());
        assert!(drivers.calls().is_empty());
    }

    // The single resume.

    #[tokio::test]
    async fn resume_runs_one_attempt_on_the_same_target_with_the_failed_session_and_the_fixed_prompt()
     {
        for backend in ["claude", "codex", "pi", "agy"] {
            let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(ok())]);
            let targets = vec![target_with("a", backend), target_with("b", backend)];
            let fixture = Fixture::new(drivers.clone(), targets).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "succeeded", "{backend}");
            assert_eq!(drivers.call(1), pair("a", "sid-1"), "{backend}");
            let prompts = drivers.prompts();
            assert_ne!(prompts[0], RESUME_PROMPT);
            assert_eq!(prompts[1], RESUME_PROMPT);
            assert_eq!(drivers.calls().len(), 2);
            assert_eq!(
                state_rows(&ran),
                triples(&[("initial", "a", "failed"), ("resume", "a", "succeeded")])
            );
            let record = fixture
                .database()
                .job_record(&ran.job_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record["prompt"].as_str().unwrap(), prompts[0]);
        }
    }

    #[tokio::test]
    async fn a_failed_resume_ends_the_job_without_a_third_attempt_or_a_fallback() {
        for tool_in_resume in [true, false] {
            let drivers = ScriptedDrivers::new(vec![
                Step::tool(resumable()),
                resumable_with_tool(tool_in_resume),
                Step::new(ok()),
            ]);
            let fixture = Fixture::new(drivers.clone(), vec![target_retry("a"), target("b")]).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "failed", "{tool_in_resume}");
            assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("resume", "a")]));
            assert_eq!(drivers.call_targets(), ["a", "a"]);
            assert_eq!(ran.job.result.next_target.as_deref(), Some("b"));
        }
    }

    #[tokio::test]
    async fn a_gated_provider_stops_the_resume_and_reports_the_next_target() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(ok())]);
        let reader: QuotaReader = {
            let drivers = drivers.clone();
            Arc::new(move |provider| {
                Ok(if provider == "codex" && !drivers.calls().is_empty() {
                    quota_full()
                } else {
                    quota_disabled()
                })
            })
        };
        let targets = vec![target_with("a", "codex"), target("b")];
        let fixture = gated(drivers.clone(), targets, reader).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.steps(), pairs(&[("initial", "a")]));
        assert_eq!(drivers.calls().len(), 1);
        assert_eq!(ran.job.result.next_target.as_deref(), Some("b"));
    }

    #[tokio::test]
    async fn failed_admission_before_the_resume_ends_the_job_without_a_fallback() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(ok())]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a"), target("b")]).await;
        let database = fixture.database().clone();
        drivers.set_after(Arc::new(move |target| {
            let (database, target) = (database.clone(), target.clone());
            Box::pin(async move { open_circuit(&database, &target).await })
        }));

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.steps(), pairs(&[("initial", "a")]));
        assert_eq!(drivers.call_targets(), ["a"]);
        assert_eq!(ran.job.result.next_target.as_deref(), Some("b"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_while_the_quota_is_read_before_the_resume_ends_the_job_cancelled() {
        let (started, release) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(ok())]);
        let reader: QuotaReader = {
            let (started, release, drivers) = (started.clone(), release.clone(), drivers.clone());
            Arc::new(move |provider| {
                if provider == "codex" && !drivers.calls().is_empty() {
                    started.store(true, Ordering::SeqCst);
                    let begun = Instant::now();
                    while !release.load(Ordering::SeqCst)
                        && begun.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                Ok(quota_disabled())
            })
        };
        let targets = vec![target_with("a", "codex"), target("b")];
        let fixture = Arc::new(gated(drivers.clone(), targets, reader).await);
        let record = submit(&fixture.ctx, fixture.request()).await.unwrap();
        let job_id = record["id"].as_str().unwrap().to_owned();
        let cancel = CancelToken::new();
        let running = {
            let (fixture, job_id, cancel) = (fixture.clone(), job_id.clone(), cancel.clone());
            tokio::spawn(async move { run_job_with(&fixture.ctx, &job_id, &cancel).await })
        };
        let begun = Instant::now();
        while !started.load(Ordering::SeqCst) {
            assert!(
                begun.elapsed() < Duration::from_secs(5),
                "the resume quota read never started"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("the cancel did not stop the job")
            .unwrap();
        release.store(true, Ordering::SeqCst);

        let ran = fixture.ran(job_id, outcome).await;
        assert_eq!(ran.state(), "cancelled");
        assert_eq!(drivers.calls().len(), 1);
        assert_eq!(ran.reasons(), ["initial"]);
    }

    #[tokio::test]
    async fn no_resume_without_a_session_id_streaming_or_after_a_timeout() {
        let cases: [(&str, DriverResult, &[&str]); 4] = [
            ("empty-session-id", transient(), &[]),
            ("no-streaming", resumable(), &["a"]),
            (
                "timeout",
                DriverResult::new(
                    DriverOutcome::Retryable,
                    "sid-1",
                    "",
                    "timed out",
                    "timeout",
                ),
                &[],
            ),
            (
                "idle-timeout",
                DriverResult::new(
                    DriverOutcome::Retryable,
                    "sid-1",
                    "",
                    "no output",
                    "idle_timeout",
                ),
                &[],
            ),
        ];
        for (case, failure, probe_fails) in cases {
            let drivers = ScriptedDrivers::with_probe_fails(
                vec![Step::tool(failure), Step::new(ok())],
                probe_fails,
            );
            let fixture = Fixture::new(drivers.clone(), vec![target("a"), target("b")]).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "failed", "{case}");
            assert_eq!(ran.steps(), pairs(&[("initial", "a")]), "{case}");
            assert_eq!(drivers.calls().len(), 1, "{case}");
        }
    }

    #[tokio::test]
    async fn a_fresh_job_stores_the_resumed_session_when_the_driver_returns_no_session_id() {
        let no_session = DriverResult::new(DriverOutcome::Success, "", "done", "", "");
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(no_session)]);
        let tgt = target("a");
        let fixture = Fixture::new(drivers, vec![tgt.clone()]).await;

        let ran = fixture
            .run(SubmitRequest {
                fresh: true,
                ..fixture.session_request("s")
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.reasons(), ["initial", "resume"]);
        let stored = fixture
            .database()
            .session(
                &fixture.project.id,
                "s",
                "worker",
                &target_execution_key(&tgt),
            )
            .await
            .unwrap();
        assert_eq!(stored, "sid-1");
    }

    #[tokio::test]
    async fn a_fresh_job_with_a_failed_resume_stores_no_session() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::tool(resumable())]);
        let tgt = target("a");
        let fixture = Fixture::new(drivers, vec![tgt.clone()]).await;

        let ran = fixture
            .run(SubmitRequest {
                fresh: true,
                ..fixture.session_request("s")
            })
            .await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.reasons(), ["initial", "resume"]);
        let stored = fixture
            .database()
            .session(
                &fixture.project.id,
                "s",
                "worker",
                &target_execution_key(&tgt),
            )
            .await
            .unwrap();
        assert_eq!(stored, "");
    }

    #[tokio::test]
    async fn a_tool_failure_in_a_retry_resumes_on_the_same_target_with_that_session() {
        let (drivers, targets) = resume_after_retry(true, ok());
        let fixture = Fixture::new(drivers.clone(), targets).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            ran.steps(),
            pairs(&[("initial", "a"), ("retry", "a"), ("resume", "a")])
        );
        assert_eq!(drivers.call(2), pair("a", "sid-1"));
        assert_eq!(drivers.prompts()[2], RESUME_PROMPT);
        assert_eq!(drivers.calls().len(), 3);
    }

    #[tokio::test]
    async fn a_tool_failure_after_a_fallback_resumes_on_the_fallback_target_with_that_session() {
        let (drivers, targets) = resume_after_fallback(true, ok());
        let fixture = Fixture::new(drivers.clone(), targets).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            ran.steps(),
            pairs(&[("initial", "a"), ("fallback", "b"), ("resume", "b")])
        );
        assert_eq!(drivers.call(2), pair("b", "sid-1"));
        assert_eq!(drivers.prompts()[2], RESUME_PROMPT);
        assert_eq!(drivers.calls().len(), 3);
    }

    #[tokio::test]
    async fn a_failed_resume_after_a_retry_or_a_fallback_ends_the_job_with_no_later_attempt() {
        for tool_in_resume in [true, false] {
            for (after_retry, reasons) in [
                (
                    true,
                    pairs(&[("initial", "a"), ("retry", "a"), ("resume", "a")]),
                ),
                (
                    false,
                    pairs(&[("initial", "a"), ("fallback", "b"), ("resume", "b")]),
                ),
            ] {
                let (drivers, targets) = if after_retry {
                    resume_after_retry(tool_in_resume, resumable())
                } else {
                    resume_after_fallback(tool_in_resume, resumable())
                };
                let fixture = Fixture::new(drivers.clone(), targets).await;

                let ran = fixture.go().await;

                assert_eq!(ran.state(), "failed", "{tool_in_resume} {after_retry}");
                assert_eq!(ran.steps(), reasons, "{tool_in_resume} {after_retry}");
                assert_eq!(drivers.calls().len(), 3);
            }
        }
    }

    #[tokio::test]
    async fn an_open_question_of_the_failed_attempt_is_expired_before_the_resumed_call_starts() {
        let asking = Step {
            ask: true,
            keep_open: true,
            ..Step::tool(resumable())
        };
        let drivers = ScriptedDrivers::new(vec![asking, Step::new(ok())]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("resume", "a")]));
        assert_eq!(
            *drivers.question_states.lock().unwrap(),
            vec![Vec::<String>::new(), vec![s("expired")]]
        );
    }

    // The new_session and backend_session_id columns.

    #[tokio::test]
    async fn new_session_is_1_for_an_initial_attempt_with_no_stored_session() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![ok()]), vec![target("a")]).await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(new_sessions(&fixture, &ran).await, [Some(1)]);
    }

    #[tokio::test]
    async fn new_session_is_0_when_a_second_job_resumes_the_stored_session() {
        let drivers = ScriptedDrivers::of(vec![ok(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;
        let first = fixture.run(fixture.session_request("s")).await;

        let second = fixture
            .run(SubmitRequest {
                prompt: s("again"),
                ..fixture.session_request("s")
            })
            .await;

        assert_eq!(drivers.calls(), pairs(&[("a", ""), ("a", "sid")]));
        assert_eq!(new_sessions(&fixture, &first).await, [Some(1)]);
        assert_eq!(new_sessions(&fixture, &second).await, [Some(0)]);
    }

    #[tokio::test]
    async fn new_session_is_1_for_a_fresh_job_even_with_a_stored_session() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;
        fixture.store_session("s", "old").await;

        let ran = fixture
            .run(SubmitRequest {
                fresh: true,
                ..fixture.session_request("s")
            })
            .await;

        assert_eq!(drivers.calls(), pairs(&[("a", "")]));
        assert_eq!(new_sessions(&fixture, &ran).await, [Some(1)]);
    }

    #[tokio::test]
    async fn new_session_is_0_then_1_when_a_fresh_session_retry_drops_the_stored_session() {
        let drivers = ScriptedDrivers::of(vec![overflow(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;
        fixture.store_session("s", "old").await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.reasons(), ["initial", "fresh_session"]);
        assert_eq!(drivers.calls(), pairs(&[("a", "old"), ("a", "")]));
        assert_eq!(new_sessions(&fixture, &ran).await, [Some(0), Some(1)]);
    }

    #[tokio::test]
    async fn new_session_is_0_for_a_resume_attempt_with_the_failed_session_id() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(resumable()), Step::new(ok())]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.reasons(), ["initial", "resume"]);
        assert_eq!(drivers.calls(), pairs(&[("a", ""), ("a", "sid-1")]));
        assert_eq!(new_sessions(&fixture, &ran).await, [Some(1), Some(0)]);
    }

    #[tokio::test]
    async fn new_session_is_1_for_a_retry_with_no_session_id() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target_retry("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.reasons(), ["initial", "retry"]);
        assert_eq!(drivers.calls(), pairs(&[("a", ""), ("a", "")]));
        assert_eq!(new_sessions(&fixture, &ran).await, [Some(1), Some(1)]);
    }

    #[tokio::test]
    async fn new_session_is_1_when_the_environment_revision_changes_and_0_when_it_stays() {
        let revision = Arc::new(std::sync::Mutex::new(s("rev-1")));
        let resolver: EnvResolver = {
            let revision = revision.clone();
            Arc::new(move |_project, _target| {
                Ok((
                    BTreeMap::from([(s("K"), s("v"))]),
                    revision.lock().unwrap().clone(),
                ))
            })
        };
        let drivers = ScriptedDrivers::of(vec![ok(), ok(), ok()]);
        let mut tgt = target("a");
        tgt.env.insert(s("K"), s("v"));
        let options = RunnerOptions {
            environment_resolver: Some(resolver),
            ..RunnerOptions::default()
        };
        let fixture =
            Fixture::build(drivers.clone(), |home| config_for(home, vec![tgt]), options).await;
        let first = fixture.run(fixture.session_request("s")).await;

        let again = || SubmitRequest {
            prompt: s("again"),
            ..fixture.session_request("s")
        };
        let same = fixture.run(again()).await;
        *revision.lock().unwrap() = s("rev-2");
        let changed = fixture.run(again()).await;

        assert_eq!(
            drivers.calls(),
            pairs(&[("a", ""), ("a", "sid"), ("a", "")])
        );
        assert_eq!(new_sessions(&fixture, &first).await, [Some(1)]);
        assert_eq!(new_sessions(&fixture, &same).await, [Some(0)]);
        assert_eq!(new_sessions(&fixture, &changed).await, [Some(1)]);
    }

    #[tokio::test]
    async fn each_attempt_records_the_worker_session_it_used() {
        let drivers = ScriptedDrivers::of(vec![ok(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("a")]).await;
        let first = fixture.run(fixture.session_request("s")).await;

        let second = fixture
            .run(SubmitRequest {
                prompt: s("again"),
                ..fixture.session_request("s")
            })
            .await;

        assert_eq!(drivers.calls(), pairs(&[("a", ""), ("a", "sid")]));
        assert_eq!(attempt_sessions(&fixture, &first).await, [Some(s("sid"))]);
        assert_eq!(attempt_sessions(&fixture, &second).await, [Some(s("sid"))]);
        let detail = fixture
            .database()
            .job_detail(&second.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail["backend_session_id"], json!("sid"));
        assert_eq!(detail["attempts"][0]["backend_session_id"], json!("sid"));
        assert_eq!(detail["attempts"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_fresh_session_retry_records_the_new_session_beside_the_old_one() {
        let drivers = ScriptedDrivers::of(vec![overflow(), ok()]);
        let fixture = Fixture::new(drivers, vec![target("a")]).await;
        fixture.store_session("s", "old").await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.reasons(), ["initial", "fresh_session"]);
        assert_eq!(
            attempt_sessions(&fixture, &ran).await,
            [Some(s("old")), Some(s("sid"))]
        );
    }

    #[tokio::test]
    async fn an_attempt_without_a_reported_session_records_none() {
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![target_retry("a")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.reasons(), ["initial", "retry"]);
        assert_eq!(
            attempt_sessions(&fixture, &ran).await,
            [None, Some(s("sid"))]
        );
    }
}

#[cfg(test)]
mod agy_tests {
    //! The agy cases of the attempt loop. They read and reset the default agy catalog
    //! cache, so each test holds `DEFAULT_CACHE_LOCK`.

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use indexmap::IndexMap;

    use super::harness::*;
    use super::*;
    use crate::config::{ProfileDeclaration, TargetSelection};
    use crate::runner::RunnerOptions;
    use crate::runner::agy_catalog::{
        CatalogRunner, DEFAULT_CACHE_LOCK, get_cached_catalog, reset_cache,
    };
    use crate::runner::submission::SubmitRequest;

    const AGY_TEST_CATALOG: &str = "Fetching available models...\r\n\
        gemini-4-argon-high\tGemini 4 Argon (High)\r\n\
        gemini-4-argon-medium\tGemini 4 Argon (Medium)\r\n\
        gemini-4-carbon-low\tGemini 4 Carbon (Low)\r\n\
        gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\r\n\
        gemini-4-carbon-high\tGemini 4 Carbon (High)\r\n\
        gemini-4-neon-low\tGemini 4 Neon (Low)\r\n\
        gemini-pro-orchestrator-neon\tOrchestrator (Neon)\r\n\
        gemini-pro-orchestrator\tOrchestrator (Carbon)\r\n";

    /// Holds the lock of the default cache, and resets the cache when the test ends.
    struct CacheGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Drop for CacheGuard {
        fn drop(&mut self) {
            reset_cache(None, None);
        }
    }

    /// Run the body on its own runtime, so that a std lock is never held across an await.
    fn with_cache<F: std::future::Future<Output = ()>>(body: F) {
        let _guard = CacheGuard(
            DEFAULT_CACHE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(body);
    }

    fn catalog_runner() -> CatalogRunner {
        Arc::new(|_timeout| Ok(AGY_TEST_CATALOG.to_owned()))
    }

    fn agy(id: &str, model: &str, reasoning: &str) -> TargetConfig {
        let mut target = TargetConfig::new(id, "agy");
        target.model = model.to_owned();
        target.reasoning = reasoning.to_owned();
        target
    }

    fn selection(ids: &[&str]) -> TargetSelection {
        TargetSelection::new(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    /// Replace the profiles of the configuration. Each profile lists (agent, target IDs) pairs.
    type AgentTargets<'a> = &'a [(&'a str, &'a [&'a str])];

    fn set_profiles(config: &mut Config, profiles: &[(&str, AgentTargets)]) {
        config.profiles = IndexMap::new();
        config.profile_declarations = IndexMap::new();
        for (name, agents) in profiles {
            let agents: IndexMap<String, TargetSelection> = agents
                .iter()
                .map(|(agent, ids)| ((*agent).to_owned(), selection(ids)))
                .collect();
            config.profiles.insert((*name).to_owned(), agents.clone());
            config.profile_declarations.insert(
                (*name).to_owned(),
                ProfileDeclaration {
                    extends: None,
                    agents,
                },
            );
        }
    }

    async fn plan_of(fixture: &Fixture, job_id: &str) -> Value {
        let record = fixture
            .database()
            .job_record(job_id)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(record["plan_json"].as_str().unwrap()).unwrap()
    }

    fn success_with_session(session: &str) -> DriverResult {
        DriverResult::new(DriverOutcome::Success, session, "done", "", "")
    }

    #[test]
    fn agy_rewrite_keeps_keys_records_level_and_variant_fallback() {
        with_cache(async {
            reset_cache(None, Some(catalog_runner()));
            let argon = agy("agy-argon", "Gemini 4 Argon (High)", "");
            let carbon = agy("agy-carbon", "Gemini 4 Carbon", "high");
            let drivers = ScriptedDrivers::of(vec![
                success_with_session("sess-1"),
                success_with_session("sess-1"),
            ]);
            let fixture = Fixture::build(
                drivers.clone(),
                |home| {
                    let mut config = config_for(home, vec![argon.clone(), carbon.clone()]);
                    set_agent_selections(
                        &mut config,
                        vec![
                            ("worker", selection(&["agy-argon"])),
                            ("advise", selection(&["agy-carbon"])),
                        ],
                    );
                    config
                },
                RunnerOptions::default(),
            )
            .await;
            let database = fixture.database();

            // A submit override rewrites the level display name and keeps the execution and session keys.
            let first = fixture
                .run(SubmitRequest {
                    reasoning: "medium".to_owned(),
                    ..fixture.request()
                })
                .await;
            assert_eq!(first.state(), "succeeded");
            assert_eq!(first.job.reasoning, "medium");
            let seen = drivers.seen.lock().unwrap().clone();
            assert_eq!(
                seen[0],
                Seen {
                    target: "agy-argon".to_owned(),
                    model: "Gemini 4 Argon (Medium)".to_owned(),
                    reasoning: None
                }
            );
            let levels: Vec<Option<String>> =
                attempt_column(database, &first.job_id, "reasoning").await;
            let models: Vec<Option<String>> =
                attempt_column(database, &first.job_id, "model").await;
            assert_eq!(levels, vec![Some("medium".to_owned())]);
            assert_eq!(models, vec![Some("Gemini 4 Argon (Medium)".to_owned())]);
            let plan = plan_of(&fixture, &first.job_id).await;
            assert_eq!(plan["targets"][0]["model"], "Gemini 4 Argon (High)");
            assert_eq!(
                plan["model_overrides"],
                json!({"agy-argon": "Gemini 4 Argon (Medium)"})
            );
            let project = &fixture.project.id;
            assert_eq!(
                database
                    .session(project, "worker", "worker", &target_execution_key(&argon))
                    .await
                    .unwrap(),
                "sess-1"
            );
            let mut rewritten = argon.clone();
            rewritten.model = "Gemini 4 Argon (Medium)".to_owned();
            assert_eq!(
                database
                    .session(
                        project,
                        "worker",
                        "worker",
                        &target_execution_key(&rewritten)
                    )
                    .await
                    .unwrap(),
                ""
            );

            // The target level rewrites the base display name when no override is given.
            let second = fixture
                .run(SubmitRequest {
                    agent: "advise".to_owned(),
                    ..fixture.request()
                })
                .await;
            assert_eq!(second.state(), "succeeded");
            assert_eq!(second.job.reasoning, "");
            let seen = drivers.seen.lock().unwrap().clone();
            assert_eq!(
                seen[1],
                Seen {
                    target: "agy-carbon".to_owned(),
                    model: "Gemini 4 Carbon (High)".to_owned(),
                    reasoning: None
                }
            );
            let levels: Vec<Option<String>> =
                attempt_column(database, &second.job_id, "reasoning").await;
            let models: Vec<Option<String>> =
                attempt_column(database, &second.job_id, "model").await;
            assert_eq!(levels, vec![Some("high".to_owned())]);
            assert_eq!(models, vec![Some("Gemini 4 Carbon (High)".to_owned())]);
            let plan = plan_of(&fixture, &second.job_id).await;
            assert_eq!(plan["targets"][0]["model"], "Gemini 4 Carbon");
            assert_eq!(
                plan["model_overrides"],
                json!({"agy-carbon": "Gemini 4 Carbon (High)"})
            );
        });
    }

    #[test]
    fn agy_invalid_model_selection_clears_cache_without_changing_classification() {
        with_cache(async {
            let calls = Arc::new(AtomicUsize::new(0));
            let counted = calls.clone();
            reset_cache(
                None,
                Some(Arc::new(move |_timeout| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Ok(AGY_TEST_CATALOG.to_owned())
                })),
            );
            let stale = DriverResult::new(
                DriverOutcome::TargetFatal,
                "",
                "",
                "invalid model selection (Gemini 4 Carbon (Low)): model removed",
                "invalid_model",
            );
            let drivers = ScriptedDrivers::of(vec![transient(), stale]);
            let fixture =
                Fixture::new(drivers, vec![agy("agy-carbon", "Gemini 4 Carbon", "")]).await;
            let request = || SubmitRequest {
                reasoning: "low".to_owned(),
                ..fixture.request()
            };

            // An unrelated transient failure leaves the catalog cache intact.
            let transient_job = fixture.run(request()).await;
            assert_eq!(transient_job.state(), "failed");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(get_cached_catalog().is_some());

            // An invalid model selection clears the cache and keeps TARGET_FATAL as target_fatal.
            let stale_job = fixture.run(request()).await;
            assert_eq!(stale_job.state(), "failed");
            assert_eq!(
                stale_job.job.result.failure_kind.as_deref(),
                Some("target_fatal")
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(get_cached_catalog().is_none());
        });
    }

    #[test]
    fn agy_catalog_read_does_not_hold_admission_lock() {
        with_cache(async {
            let drivers = ScriptedDrivers::of(vec![ok()]);
            let fixture =
                Fixture::new(drivers, vec![agy("agy-carbon", "Gemini 4 Carbon", "")]).await;
            let admission_lock = fixture.ctx.admission.lock.clone();
            let lock_free_during_fetch = Arc::new(AtomicBool::new(false));
            let flag = lock_free_during_fetch.clone();
            reset_cache(
                None,
                Some(Arc::new(move |_timeout| {
                    flag.store(admission_lock.try_lock().is_ok(), Ordering::SeqCst);
                    Ok(AGY_TEST_CATALOG.to_owned())
                })),
            );

            let ran = fixture
                .run(SubmitRequest {
                    reasoning: "medium".to_owned(),
                    ..fixture.request()
                })
                .await;

            assert_eq!(ran.state(), "succeeded");
            assert!(lock_free_during_fetch.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn review_of_matches_agy_base_model_names_and_stored_variants() {
        with_cache(async {
            reset_cache(None, Some(catalog_runner()));
            let targets = vec![
                agy("agy-argon-base", "Gemini 4 Argon", ""),
                agy("agy-argon-med", "Gemini 4 Argon (Medium)", ""),
                agy("agy-carbon-id", "gemini-4-carbon", ""),
                agy("agy-carbon-id-low", "gemini-4-carbon-low", ""),
                agy("agy-orch-neon", "Orchestrator (Neon)", ""),
                agy("agy-orch-carbon", "Orchestrator (Carbon)", ""),
                {
                    let mut target = TargetConfig::new("codex-high", "codex");
                    target.model = "gpt-5-high".to_owned();
                    target
                },
                {
                    let mut target = TargetConfig::new("codex-low", "codex");
                    target.model = "gpt-5-low".to_owned();
                    target
                },
            ];
            let drivers = ScriptedDrivers::of(vec![ok(); 8]);
            let fixture = Fixture::build(
                drivers,
                |home| {
                    let mut config = config_for(home, targets);
                    set_profiles(
                        &mut config,
                        &[
                            (
                                "argon",
                                &[
                                    ("worker", &["agy-argon-base"]),
                                    ("review", &["agy-argon-med", "agy-carbon-id-low"]),
                                ],
                            ),
                            (
                                "carbon-id",
                                &[
                                    ("worker", &["agy-carbon-id"]),
                                    ("review", &["agy-carbon-id-low", "agy-orch-carbon"]),
                                ],
                            ),
                            (
                                "orch",
                                &[
                                    ("worker", &["agy-orch-neon"]),
                                    ("review", &["agy-orch-neon", "agy-orch-carbon"]),
                                ],
                            ),
                            (
                                "codex",
                                &[
                                    ("worker", &["codex-high"]),
                                    ("review", &["codex-high", "codex-low"]),
                                ],
                            ),
                        ],
                    );
                    config.default_profile = "argon".to_owned();
                    config
                },
                RunnerOptions::default(),
            )
            .await;
            let worker = |profile: &str, reasoning: &str| SubmitRequest {
                profile: profile.to_owned(),
                reasoning: reasoning.to_owned(),
                ..fixture.request()
            };
            let review = |profile: &str, source: &str| SubmitRequest {
                agent: "review".to_owned(),
                profile: profile.to_owned(),
                review_of: vec![source.to_owned()],
                ..fixture.request()
            };

            // A display name variant in model_overrides excludes the agy target of the same base (Medium).
            let implemented = fixture.run(worker("argon", "high")).await;
            let reviewed = fixture.run(review("argon", &implemented.job_id)).await;
            assert_eq!(reviewed.job.target_id, "agy-carbon-id-low");
            let plan = plan_of(&fixture, &reviewed.job_id).await;
            assert_eq!(plan["excluded_targets"], json!(["agy-argon-med"]));

            // An ID form variant in model_overrides excludes the agy target of the same base (id-low).
            let implemented = fixture.run(worker("carbon-id", "high")).await;
            let reviewed = fixture.run(review("carbon-id", &implemented.job_id)).await;
            assert_eq!(reviewed.job.target_id, "agy-orch-carbon");

            // Parentheses that are not a level keep Orchestrator (Neon) and Orchestrator (Carbon) apart.
            let implemented = fixture.run(worker("orch", "")).await;
            let reviewed = fixture.run(review("orch", &implemented.job_id)).await;
            assert_eq!(reviewed.job.target_id, "agy-orch-carbon");

            // A target of another backend keeps exact matching: gpt-5-high does not exclude gpt-5-low.
            let implemented = fixture.run(worker("codex", "")).await;
            let reviewed = fixture.run(review("codex", &implemented.job_id)).await;
            assert_eq!(reviewed.job.target_id, "codex-low");
        });
    }
}

#[cfg(test)]
mod execution_tests {
    //! The runner cases that a scripted driver and the job fixture show without the Runtime. The Runtime tests cover
    //! the scheduler, `cancel_job`, shutdown and the notifier wiring.

    use std::sync::Mutex;

    use super::harness::*;
    use super::*;
    use crate::config::RetryPolicy;
    use crate::runner::drivers::AttemptRequest;
    use crate::runner::planning::{execution_plan_data, resolve_execution_plan};
    use crate::runner::submission::SubmitRequest;
    use crate::runner::test_support::capture_logs;
    use crate::runner::tokens::TokenSnapshot;
    use crate::runner::{RunnerOptions, run_job, run_job_with};
    use crate::runtime::test_support::eventually;

    const PAST: &str = "2000-01-01T00:00:00+00:00";

    fn s(text: &str) -> String {
        text.to_owned()
    }

    fn codex(id: &str, model: &str) -> TargetConfig {
        let mut target = TargetConfig::new(id, "codex");
        target.model = model.to_owned();
        target
    }

    /// A target whose circuit is open until the past, with a failure count and a cool down.
    async fn half_open(
        fixture: &Fixture,
        target: &TargetConfig,
        failures: i64,
        cooldown: i64,
    ) -> String {
        let key = target_execution_key(target);
        let row_key = key.clone();
        fixture
            .database()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s) VALUES (?, ?, ?, ?)",
                    rusqlite::params![row_key, failures, PAST, cooldown],
                )
            })
            .await
            .unwrap();
        key
    }

    async fn health(fixture: &Fixture, key: &str) -> crate::store::health::TargetHealth {
        fixture.database().target_health(key).await.unwrap()
    }

    #[tokio::test]
    async fn a_target_fatal_probe_does_not_double_the_cool_down() {
        let primary = target("primary");
        let fixture = Fixture::new(ScriptedDrivers::of(vec![fatal()]), vec![primary.clone()]).await;
        let key = half_open(&fixture, &primary, 1, 77).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        let after = health(&fixture, &key).await;
        assert!(!after.circuit_open_until.is_empty());
        assert_eq!(after.cooldown_s, 77);
        assert_eq!(after.probe_job_id, "");
    }

    #[tokio::test]
    async fn outcomes_that_do_not_count_release_the_probe_and_keep_the_circuit() {
        let results = [
            DriverResult::new(
                DriverOutcome::Retryable,
                "",
                "",
                "overflow",
                "context_overflow",
            ),
            DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled"),
            DriverResult::new(
                DriverOutcome::RequestFatal,
                "",
                "",
                "request failure",
                "request_error",
            ),
        ];
        for result in results {
            let primary = target("primary");
            let fixture = Fixture::new(
                ScriptedDrivers::of(vec![result.clone(); 4]),
                vec![primary.clone()],
            )
            .await;
            let key = half_open(&fixture, &primary, 2, 60).await;

            fixture.go().await;

            let after = health(&fixture, &key).await;
            assert_eq!(after.consecutive_failures, 2, "{result:?}");
            assert_eq!(after.probe_job_id, "", "{result:?}");
            assert_eq!(after.circuit_open_until, PAST, "{result:?}");
        }
    }

    #[tokio::test]
    async fn a_transient_failure_falls_back_and_stores_the_last_attempt_metadata() {
        let drivers = ScriptedDrivers::of(vec![transient(), transient()]);
        let fixture = Fixture::new(
            drivers.clone(),
            vec![
                codex("one", "public-model-a"),
                codex("two", "public-model-b"),
            ],
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(drivers.call_targets(), ["one", "two"]);
        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.job.result.failure_kind.as_deref(), Some("transient"));
        assert_eq!(ran.job.result.model.as_deref(), Some("public-model-b"));
        assert!(ran.job.result.duration_ms.is_some());
    }

    fn write_in(request: &AttemptRequest, name: &str, text: &str) {
        std::fs::write(request.cwd.join(name), text).unwrap();
    }

    /// A step that changes files in the working folder of the call, as a worker CLI does.
    fn changing(result: DriverResult, files: &'static [(&'static str, &'static str)]) -> Step {
        Step {
            respond: Some(Arc::new(move |request| {
                for (name, text) in files {
                    write_in(request, name, text);
                }
                result.clone()
            })),
            ..Step::new(ok())
        }
    }

    fn checkout(fixture: &Fixture) -> std::path::PathBuf {
        std::path::PathBuf::from(&fixture.project.root)
    }

    fn entries(folder: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_worker_job_leaves_its_changes_and_the_dirty_checkout_alone() {
        let drivers = ScriptedDrivers::new(vec![changing(ok(), &[("result.txt", "created\n")])]);
        let fixture = Fixture::new(drivers, vec![target("primary")]).await;
        let root = checkout(&fixture);
        std::fs::write(root.join("README.md"), "dirty\n").unwrap();

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            std::fs::read_to_string(root.join("result.txt")).unwrap(),
            "created\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("README.md")).unwrap(),
            "dirty\n"
        );
    }

    #[tokio::test]
    async fn a_worker_job_without_changes_and_the_read_workflows_leave_the_checkout_empty() {
        for agent in ["worker", "review", "advise", "general"] {
            let fixture =
                Fixture::new(ScriptedDrivers::of(vec![ok()]), vec![target("primary")]).await;

            let ran = fixture
                .run(SubmitRequest {
                    agent: s(agent),
                    ..fixture.request()
                })
                .await;

            assert_eq!(ran.state(), "succeeded", "{agent}");
            assert!(entries(&checkout(&fixture)).is_empty(), "{agent}");
        }
    }

    #[tokio::test]
    async fn a_mutating_review_succeeds_and_leaves_its_changes() {
        let drivers = ScriptedDrivers::new(vec![changing(ok(), &[("result.txt", "review\n")])]);
        let fixture = Fixture::new(drivers, vec![target("primary")]).await;

        let ran = fixture
            .run(SubmitRequest {
                agent: s("review"),
                ..fixture.request()
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert!(checkout(&fixture).join("result.txt").exists());
    }

    #[tokio::test]
    async fn a_failed_job_leaves_the_changes_of_the_driver_and_the_next_job_runs_on_them() {
        const FILES: &[(&str, &str)] = &[
            ("README.md", "agent change\n"),
            ("partial.txt", "partial\n"),
        ];
        let drivers = ScriptedDrivers::new(vec![
            changing(transient(), FILES),
            changing(transient(), FILES),
        ]);
        let fixture = Fixture::new(drivers, vec![target("primary")]).await;
        let root = checkout(&fixture);

        let first = fixture.go().await;

        assert_eq!(first.state(), "failed");
        assert_eq!(
            std::fs::read_to_string(root.join("README.md")).unwrap(),
            "agent change\n"
        );
        assert!(root.join("partial.txt").exists());
        std::fs::write(root.join("README.md"), "operator change\n").unwrap();

        let second = fixture.go().await;

        assert_eq!(second.state(), "failed");
        assert_eq!(
            std::fs::read_to_string(root.join("README.md")).unwrap(),
            "agent change\n"
        );
    }

    #[tokio::test]
    async fn another_agent_keeps_its_role_and_session_in_the_plan_and_the_backend_sessions() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![ok()]), vec![target("primary")]).await;

        let ran = fixture
            .run(SubmitRequest {
                agent: s("general"),
                session: s("shared"),
                ..fixture.request()
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.job.agent, "general");
        assert_eq!(ran.job.session, "shared");
        let record = fixture
            .database()
            .job_record(&ran.job_id)
            .await
            .unwrap()
            .unwrap();
        let plan: Value = serde_json::from_str(record["plan_json"].as_str().unwrap()).unwrap();
        assert_eq!(plan["agent"], "general");
        let project_id = fixture.project.id.clone();
        let agents: Vec<String> = fixture
            .database()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT agent FROM backend_sessions WHERE project_id=? AND session='shared'",
                )?;
                statement
                    .query_map([project_id], |row| row.get(0))?
                    .collect()
            })
            .await
            .unwrap();
        assert_eq!(agents, ["general"]);
    }

    #[tokio::test]
    async fn the_plan_keeps_the_fallback_targets_and_their_arguments_without_an_attempt_limit() {
        let safe = target_with("safe", "pi");
        let mut fallback = target_with("fallback", "pi");
        fallback.args = vec![s("--export"), s("out.html")];
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![safe, fallback]).await;

        let job_id = fixture
            .submit_job(SubmitRequest {
                agent: s("review"),
                ..fixture.request()
            })
            .await;

        let record = fixture
            .database()
            .job_record(&job_id)
            .await
            .unwrap()
            .unwrap();
        let plan: Value = serde_json::from_str(record["plan_json"].as_str().unwrap()).unwrap();
        assert!(plan["selection"].get("max_attempts").is_none());
        let ids: Vec<&str> = plan["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|target| target["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["safe", "fallback"]);
        assert_eq!(plan["targets"][1]["args"], json!(["--export", "out.html"]));
    }

    fn env_of(call: &std::collections::BTreeMap<String, String>, key: &str) -> String {
        call.get(key).cloned().unwrap_or_default()
    }

    /// A resolver that binds `key` to the current text of `value` and counts its calls.
    fn binding(
        key: &'static str,
        value: &Arc<std::sync::Mutex<String>>,
        calls: &Arc<AtomicU64Counter>,
    ) -> EnvResolver {
        let (value, calls) = (value.clone(), calls.clone());
        Arc::new(move |_project, _target| {
            calls.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let current = value.lock().unwrap().clone();
            Ok((BTreeMap::from([(s(key), current.clone())]), current))
        })
    }

    #[derive(Default)]
    struct AtomicU64Counter(std::sync::atomic::AtomicU64);

    fn env_target(env_key: &str) -> TargetConfig {
        let mut tgt = target("primary");
        tgt.env.insert(s(env_key), s("global"));
        tgt
    }

    async fn env_fixture(
        drivers: Arc<ScriptedDrivers>,
        tgt: TargetConfig,
        resolver: EnvResolver,
    ) -> Fixture {
        let options = RunnerOptions {
            environment_resolver: Some(resolver),
            ..RunnerOptions::default()
        };
        Fixture::build(drivers, |home| config_for(home, vec![tgt]), options).await
    }

    #[tokio::test]
    async fn a_plan_without_environment_targets_never_calls_the_resolver() {
        let value = Arc::new(std::sync::Mutex::new(s("current")));
        let calls = Arc::new(AtomicU64Counter::default());
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = env_fixture(
            drivers.clone(),
            env_target("CURRENT_ONLY"),
            binding("CURRENT_ONLY", &value, &calls),
        )
        .await;
        // A plan from before environment bindings has no environment_targets key.
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();
        let mut data = execution_plan_data(&plan);
        data.as_object_mut().unwrap().remove("environment_targets");
        fixture
            .database()
            .create_job(crate::store::jobs::NewJob {
                job_id: s("legacy-env-snapshot"),
                project_id: fixture.project.id.clone(),
                agent: s("worker"),
                profile: s("balanced"),
                prompt: s("legacy"),
                plan_json: crate::runner::planning::dumps_unicode(&data),
                session: s("legacy"),
                ..crate::store::jobs::NewJob::default()
            })
            .await
            .unwrap();

        let outcome = run_job(&fixture.ctx, "legacy-env-snapshot").await;
        let ran = fixture.ran(s("legacy-env-snapshot"), outcome).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(calls.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(
            drivers
                .envs
                .lock()
                .unwrap()
                .iter()
                .all(|call| !call.contains_key("CURRENT_ONLY"))
        );
    }

    #[tokio::test]
    async fn a_queued_job_binds_the_environment_that_is_current_when_it_runs() {
        let value = Arc::new(std::sync::Mutex::new(s("before")));
        let calls = Arc::new(AtomicU64Counter::default());
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = env_fixture(
            drivers.clone(),
            env_target("RESTART_VALUE"),
            binding("RESTART_VALUE", &value, &calls),
        )
        .await;
        let job_id = fixture.submit_job(fixture.request()).await;
        *value.lock().unwrap() = s("after");

        let outcome = run_job(&fixture.ctx, &job_id).await;
        let ran = fixture.ran(job_id, outcome).await;

        assert_eq!(ran.state(), "succeeded");
        let envs = drivers.envs.lock().unwrap().clone();
        assert_eq!(envs.len(), 1);
        assert_eq!(env_of(&envs[0], "RESTART_VALUE"), "after");
    }

    #[tokio::test]
    async fn a_job_copied_from_a_failed_job_binds_the_rotated_environment() {
        let value = Arc::new(std::sync::Mutex::new(s("first")));
        let calls = Arc::new(AtomicU64Counter::default());
        let request_fatal = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "first failure",
            "execution_error",
        );
        let drivers = ScriptedDrivers::of(vec![request_fatal, ok()]);
        let fixture = env_fixture(
            drivers.clone(),
            env_target("ROTATION"),
            binding("ROTATION", &value, &calls),
        )
        .await;
        let first = fixture.go().await;
        assert_eq!(first.state(), "failed");
        *value.lock().unwrap() = s("second");

        let retried = fixture
            .run(SubmitRequest {
                from_job: first.job_id.clone(),
                target: s("primary"),
                ..fixture.request()
            })
            .await;

        assert_eq!(retried.state(), "succeeded");
        assert_eq!(
            fixture
                .database()
                .job(&first.job_id)
                .await
                .unwrap()
                .unwrap()
                .state
                .to_string(),
            "failed"
        );
        let envs = drivers.envs.lock().unwrap().clone();
        let seen: Vec<String> = envs.iter().map(|call| env_of(call, "ROTATION")).collect();
        assert_eq!(seen, ["first", "second"]);
    }

    #[tokio::test]
    async fn a_failing_environment_resolution_releases_the_claimed_probe() {
        let primary = env_target("LOCAL");
        let resolver: EnvResolver = Arc::new(|_project, _target| Err(s("resolution stopped")));
        let fixture = env_fixture(ScriptedDrivers::of(vec![ok()]), primary.clone(), resolver).await;
        let key = half_open(&fixture, &primary, 0, 60).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        let after = health(&fixture, &key).await;
        assert_eq!(after.probe_job_id, "");
        assert_eq!(after.circuit_open_until, PAST);
    }

    #[tokio::test]
    async fn concurrent_projects_keep_their_own_environment_while_the_target_serializes() {
        let mut primary = env_target("PROJECT_BINDING");
        primary.max_concurrency = 1;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let drivers =
            ScriptedDrivers::new(vec![Step::gated(ok(), &gate), Step::gated(ok(), &gate)]);
        let resolver: EnvResolver = Arc::new(|project, _target| {
            let name = std::path::Path::new(&project.root)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            Ok((
                BTreeMap::from([(s("PROJECT_BINDING"), format!("{name}-secret"))]),
                name,
            ))
        });
        let fixture = Arc::new(env_fixture(drivers.clone(), primary, resolver).await);
        let other_root = fixture.dir.path().join("project-b");
        std::fs::create_dir_all(&other_root).unwrap();
        let other = crate::runner::projects::resolve_project(
            fixture.database(),
            &fixture.config,
            &other_root.to_string_lossy(),
        )
        .await
        .unwrap();
        let first_job = fixture.submit_job(fixture.request()).await;
        let second_job = fixture
            .submit_job(SubmitRequest::new(other.id.clone(), "worker", "isolated"))
            .await;
        let cancel = CancelToken::new();
        let first = fixture.spawn_job(&first_job, &cancel);
        drivers.started.notified().await;
        let second = fixture.spawn_job(&second_job, &cancel);
        // The second project waits for the capacity of the target.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(drivers.calls().len(), 1);
        gate.close();
        first.await.unwrap();
        second.await.unwrap();

        let envs = drivers.envs.lock().unwrap().clone();
        let mut seen: Vec<String> = envs
            .iter()
            .map(|call| env_of(call, "PROJECT_BINDING"))
            .collect();
        seen.sort();
        assert_eq!(seen, ["project-b-secret", "repo-secret"]);
        assert_eq!(*drivers.active.lock().unwrap(), vec![1, 1]);
    }

    #[tokio::test]
    async fn the_bound_environment_reaches_every_attempt_and_is_not_stored_or_logged() {
        let (_guard, events) = capture_logs();
        let mut primary = env_target("LOCAL_ONLY");
        primary.retry = RetryPolicy {
            attempts: 2,
            codes: vec![s("temporary")],
            patterns: Vec::new(),
        };
        let resolver: EnvResolver = Arc::new(|_project, _target| {
            Ok((
                BTreeMap::from([
                    (s("SHARED_ONLY"), s("SYNTHETIC_PROJECT_VALUE")),
                    (s("LOCAL_ONLY"), s("SYNTHETIC_LOCAL_VALUE")),
                ]),
                s("revision"),
            ))
        });
        let retryable = DriverResult::new(DriverOutcome::Retryable, "", "", "retry", "temporary");
        let drivers = ScriptedDrivers::of(vec![retryable, ok()]);
        let fixture = env_fixture(drivers.clone(), primary, resolver).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        let envs = drivers.envs.lock().unwrap().clone();
        assert_eq!(envs.len(), 2);
        for call in &envs {
            assert_eq!(env_of(call, "SHARED_ONLY"), "SYNTHETIC_PROJECT_VALUE");
            assert_eq!(env_of(call, "LOCAL_ONLY"), "SYNTHETIC_LOCAL_VALUE");
        }
        let record = fixture
            .database()
            .job_record(&ran.job_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !serde_json::to_string(&record)
                .unwrap()
                .contains("SYNTHETIC_")
        );
        assert!(!format!("{:?}", events.lock().unwrap()).contains("SYNTHETIC_"));
    }

    fn success_with(session: &str) -> DriverResult {
        DriverResult::new(DriverOutcome::Success, session, "done", "", "")
    }

    fn fresh_request(fixture: &Fixture, prompt: &str, session: &str) -> SubmitRequest {
        SubmitRequest {
            prompt: s(prompt),
            fresh: true,
            ..fixture.session_request(session)
        }
    }

    async fn store(fixture: &Fixture, session: &str, key: &str, backend_session: &str) {
        fixture
            .database()
            .store_session(&fixture.project.id, session, "worker", key, backend_session)
            .await
            .unwrap();
    }

    async fn stored(fixture: &Fixture, session: &str, key: &str) -> String {
        fixture
            .database()
            .session(&fixture.project.id, session, "worker", key)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_fresh_job_bypasses_the_session_and_clears_the_prior_sessions_of_its_stream() {
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let drivers =
            ScriptedDrivers::of(vec![success_with("new-session-1"), success_with("next")]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;
        store(&fixture, "feature", &key, "old-session-1").await;
        store(&fixture, "feature", "secondary-key", "old-session-2").await;
        store(&fixture, "unrelated", &key, "unrelated-session").await;
        assert_eq!(stored(&fixture, "feature", &key).await, "old-session-1");
        assert_eq!(
            stored(&fixture, "feature", "secondary-key").await,
            "old-session-2"
        );

        let fresh = fixture
            .run(fresh_request(&fixture, "fresh request prompt", "feature"))
            .await;

        assert_eq!(fresh.state(), "succeeded");
        assert_eq!(drivers.call(0), (s("primary"), String::new()));
        assert_eq!(drivers.prompts()[0], "fresh request prompt");
        assert_eq!(stored(&fixture, "feature", "secondary-key").await, "");
        assert_eq!(stored(&fixture, "feature", &key).await, "new-session-1");
        assert_eq!(
            stored(&fixture, "unrelated", &key).await,
            "unrelated-session"
        );

        let standard = fixture
            .run(SubmitRequest {
                prompt: s("next standard prompt"),
                ..fixture.session_request("feature")
            })
            .await;

        assert_eq!(standard.state(), "succeeded");
        assert_eq!(drivers.call(1), (s("primary"), s("new-session-1")));
        assert_eq!(drivers.prompts()[1], "next standard prompt");
    }

    #[tokio::test]
    async fn a_fresh_job_falls_back_fresh_and_its_success_resets_the_sessions() {
        let (primary, secondary) = (
            target_with("primary", "codex"),
            target_with("secondary", "codex"),
        );
        let (primary_key, secondary_key) = (
            target_execution_key(&primary),
            target_execution_key(&secondary),
        );
        let drivers = ScriptedDrivers::of(vec![transient(), success_with("secondary-session")]);
        let fixture = Fixture::new(drivers.clone(), vec![primary, secondary]).await;
        store(&fixture, "stream", &primary_key, "old-primary-session").await;
        store(&fixture, "stream", &secondary_key, "old-secondary-session").await;

        let ran = fixture
            .run(fresh_request(&fixture, "failover prompt", "stream"))
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            drivers.calls(),
            pairs(&[("primary", ""), ("secondary", "")])
        );
        assert_eq!(drivers.prompts(), ["failover prompt", "failover prompt"]);
        // A fresh success replaces the conversation, so the other target's stored session is cleared.
        assert_eq!(stored(&fixture, "stream", &primary_key).await, "");
        assert_eq!(
            stored(&fixture, "stream", &secondary_key).await,
            "secondary-session"
        );
    }

    #[tokio::test]
    async fn a_failed_fresh_job_keeps_the_old_session_and_its_copy_runs_fresh() {
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let request_fatal = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "fatal error",
            "request_error",
        );
        let drivers = ScriptedDrivers::of(vec![request_fatal, success_with("retry-session")]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;
        store(&fixture, "stream", &key, "old-session").await;

        let failed = fixture
            .run(fresh_request(&fixture, "retry prompt", "stream"))
            .await;

        assert_eq!(failed.state(), "failed");
        assert_eq!(stored(&fixture, "stream", &key).await, "old-session");

        let retried = fixture
            .run(SubmitRequest {
                from_job: failed.job_id.clone(),
                target: s("primary"),
                ..fixture.request()
            })
            .await;

        let record = fixture
            .database()
            .job_record(&retried.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record["fresh"].as_i64(), Some(1));
        assert_eq!(record["from_job"].as_str(), Some(failed.job_id.as_str()));
        assert_eq!(retried.state(), "succeeded");
        assert_eq!(drivers.calls(), pairs(&[("primary", ""), ("primary", "")]));
        assert_eq!(drivers.prompts(), ["retry prompt", "retry prompt"]);
        assert_eq!(stored(&fixture, "stream", &key).await, "retry-session");
    }

    #[tokio::test]
    async fn a_fresh_job_that_returns_no_session_clears_the_old_session_and_stores_none() {
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let fixture =
            Fixture::new(ScriptedDrivers::of(vec![success_with("")]), vec![primary]).await;
        store(&fixture, "stream", &key, "old-session").await;
        assert_eq!(stored(&fixture, "stream", &key).await, "old-session");

        let ran = fixture
            .run(fresh_request(&fixture, "stateless prompt", "stream"))
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(stored(&fixture, "stream", &key).await, "");
    }

    #[tokio::test]
    async fn the_fresh_flag_of_a_queued_row_survives_a_restart() {
        let drivers = ScriptedDrivers::of(vec![success_with("restarted-session")]);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();
        fixture
            .database()
            .create_job(crate::store::jobs::NewJob {
                job_id: s("queued-fresh"),
                project_id: fixture.project.id.clone(),
                agent: s("worker"),
                profile: s("balanced"),
                prompt: s("fresh restart prompt"),
                plan_json: crate::runner::planning::dumps_unicode(&execution_plan_data(&plan)),
                session: s("worker"),
                fresh: true,
                ..crate::store::jobs::NewJob::default()
            })
            .await
            .unwrap();
        store(
            &fixture,
            "worker",
            &target_execution_key(&fixture.config.targets[0]),
            "stale",
        )
        .await;

        let outcome = run_job(&fixture.ctx, "queued-fresh").await;
        let ran = fixture.ran(s("queued-fresh"), outcome).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(drivers.calls(), pairs(&[("primary", "")]));
        assert_eq!(drivers.prompts(), ["fresh restart prompt"]);
    }

    #[tokio::test]
    async fn a_cancelled_fresh_job_keeps_the_old_sessions_when_the_backend_reports_success() {
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let cancel = CancelToken::new();
        let racing = Step {
            respond: Some({
                let cancel = cancel.clone();
                Arc::new(move |_request| {
                    // The cancel arrives as the backend reports success.
                    cancel.cancel();
                    success_with("unwanted-fresh-session")
                })
            }),
            ..Step::new(ok())
        };
        let fixture = Fixture::new(ScriptedDrivers::new(vec![racing]), vec![primary]).await;
        store(&fixture, "stream", &key, "old-session").await;

        let job_id = fixture
            .submit_job(fresh_request(&fixture, "cancelled prompt", "stream"))
            .await;
        let outcome = run_job_with(&fixture.ctx, &job_id, &cancel).await;
        let ran = fixture.ran(job_id, outcome).await;

        assert!(
            ["cancelled", "interrupted"].contains(&ran.state().as_str()),
            "{}",
            ran.state()
        );
        assert_eq!(stored(&fixture, "stream", &key).await, "old-session");
    }

    async fn fresh_commit_fails(trigger: &'static str, name: &'static str) {
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let fixture = Fixture::new(
            ScriptedDrivers::of(vec![success_with("new-session")]),
            vec![primary],
        )
        .await;
        store(&fixture, "stream", &key, "old-session").await;
        fixture
            .database()
            .write(move |tx| tx.execute_batch(trigger))
            .await
            .unwrap();

        let ran = fixture
            .run(fresh_request(&fixture, "failing prompt", "stream"))
            .await;

        assert_eq!(ran.state(), "failed");
        fixture
            .database()
            .write(move |tx| tx.execute_batch(&format!("DROP TRIGGER {name}")))
            .await
            .unwrap();
        assert_eq!(stored(&fixture, "stream", &key).await, "old-session");
    }

    #[tokio::test]
    async fn a_failed_session_write_rolls_the_fresh_success_back_and_keeps_the_old_session() {
        fresh_commit_fails(
            "CREATE TRIGGER fail_fresh BEFORE INSERT ON backend_sessions BEGIN SELECT RAISE(FAIL, 'session insert failed'); END;",
            "fail_fresh",
        )
        .await;
    }

    #[tokio::test]
    async fn a_rejected_succeeded_state_keeps_the_old_session_of_a_fresh_job() {
        fresh_commit_fails(
            "CREATE TRIGGER reject_succeeded BEFORE UPDATE OF state ON jobs FOR EACH ROW WHEN NEW.state = 'succeeded' BEGIN SELECT RAISE(FAIL, 'reject succeeded state'); END;",
            "reject_succeeded",
        )
        .await;
    }

    struct StubAsk {
        issued: Mutex<Vec<String>>,
        revoked: Mutex<Vec<String>>,
    }

    impl AskRegistry for StubAsk {
        fn issue_token(
            &self,
            job_id: &str,
            _timeout_s: u64,
            _started_at: f64,
            _attempt: Option<i64>,
        ) -> String {
            self.issued.lock().unwrap().push(job_id.to_owned());
            s("token-1")
        }

        fn revoke_token(&self, job_id: &str) {
            self.revoked.lock().unwrap().push(job_id.to_owned());
        }
    }

    fn ask_stub() -> Arc<StubAsk> {
        Arc::new(StubAsk {
            issued: Mutex::new(Vec::new()),
            revoked: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn an_attempt_without_an_ask_registry_has_no_ask_env_and_no_steps_instruction() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        let envs = drivers.envs.lock().unwrap().clone();
        assert_eq!(
            envs,
            vec![BTreeMap::from([(s("REFRACT_JOB_ID"), ran.job_id.clone())])]
        );
        assert_eq!(*drivers.instructions.lock().unwrap(), vec![String::new()]);
    }

    #[tokio::test]
    async fn an_attempt_with_an_ask_registry_gets_the_ask_env_and_the_steps_instruction_and_revokes_the_token()
     {
        let ask = ask_stub();
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let options = RunnerOptions {
            ask_registry: Some(ask.clone()),
            ..RunnerOptions::default()
        };
        let fixture = Fixture::build(
            drivers.clone(),
            |home| config_for(home, vec![target("primary")]),
            options,
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        let envs = drivers.envs.lock().unwrap().clone();
        let keys: Vec<&str> = envs[0].keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "REFRACT_ASK_TIMEOUT_S",
                "REFRACT_ASK_TOKEN",
                "REFRACT_ASK_URL",
                "REFRACT_JOB_ID"
            ]
        );
        assert_eq!(
            envs[0]["REFRACT_ASK_URL"],
            format!("http://{}:{}/ask", fixture.config.host, fixture.config.port)
        );
        assert_eq!(envs[0]["REFRACT_ASK_TOKEN"], "token-1");
        assert_eq!(
            *drivers.instructions.lock().unwrap(),
            vec![STEPS_INSTRUCTION.to_owned()]
        );
        assert_eq!(*ask.issued.lock().unwrap(), vec![ran.job_id.clone()]);
        assert_eq!(*ask.revoked.lock().unwrap(), vec![ran.job_id]);
    }

    #[tokio::test]
    async fn agy_jobs_of_one_session_keep_the_same_instruction_folder() {
        let drivers = ScriptedDrivers::of(vec![ok(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target_with("primary", "agy")]).await;

        let first = fixture.run(fixture.session_request("s")).await;
        let second = fixture.run(fixture.session_request("s")).await;

        assert_eq!(
            (first.state(), second.state()),
            ("succeeded".to_owned(), "succeeded".to_owned())
        );
        let run_dirs = drivers.run_dirs.lock().unwrap().clone();
        let (one, two) = (run_dirs[0].clone().unwrap(), run_dirs[1].clone().unwrap());
        // A resumed agy conversation keeps the first --add-dir as its command folder, so the folder must outlive the job.
        assert_eq!(one, two);
        assert!(
            !fixture
                .config
                .home
                .join("runs")
                .join(&first.job_id)
                .exists()
        );
    }

    async fn attempt_write_fails(trigger: &'static str) -> (Ran, Arc<ScriptedDrivers>) {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;
        fixture
            .database()
            .write(move |tx| tx.execute_batch(trigger))
            .await
            .unwrap();
        (fixture.go().await, drivers)
    }

    #[tokio::test]
    async fn a_failing_attempt_start_fails_the_job_as_request_fatal_without_a_driver_call() {
        let (ran, drivers) = attempt_write_fails(
            "CREATE TRIGGER no_attempt BEFORE INSERT ON attempts BEGIN SELECT RAISE(FAIL, 'start broke'); END;",
        )
        .await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(
            ran.job.result.failure_kind.as_deref(),
            Some("request_fatal")
        );
        assert!(drivers.calls().is_empty());
    }

    #[tokio::test]
    async fn a_stream_persistence_failure_does_not_fail_the_job_or_change_its_result() {
        let drivers = ScriptedDrivers::new(vec![Step::tool(DriverResult::new(
            DriverOutcome::Success,
            "sess-fail",
            "terminal result text",
            "",
            "",
        ))]);
        let fixture = Fixture::new(drivers, vec![target("primary")]).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        // A folder in the place of the stream file makes every append fail.
        std::fs::create_dir_all(fixture.database().stream_path(&job_id)).unwrap();

        let outcome = run_job(&fixture.ctx, &job_id).await;
        let ran = fixture.ran(job_id, outcome).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.job.result.text, "terminal result text");
    }

    #[tokio::test]
    async fn a_cancel_before_the_first_attempt_returns_cancelled_without_a_driver_call() {
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();

        let result = fixture
            .ctx
            .executor
            .execute(ExecuteParams {
                job_id,
                project: fixture.project.clone(),
                agent: s("worker"),
                session: s("s"),
                plan,
                prompt: s("p"),
                cwd: checkout(&fixture),
                cancel,
                fresh: false,
                phase: None,
                session_key: None,
            })
            .await
            .unwrap();

        assert_eq!(result.result.outcome, DriverOutcome::Cancelled);
        assert_eq!(result.outcome.failure_kind, Some("cancelled"));
        assert!(drivers.calls().is_empty());
    }

    fn telemetry(data: Value) -> Value {
        json!({"kind": "telemetry.updated", "entity_id": "", "data": data})
    }

    fn tokens(ran: &Ran) -> Vec<(String, Option<i64>)> {
        ran.job
            .result
            .tokens
            .clone()
            .expect("job tokens")
            .into_iter()
            .collect()
    }

    fn token(ran: &Ran, key: &str) -> Option<i64> {
        tokens(ran)
            .into_iter()
            .find(|(name, _)| name == key)
            .unwrap_or_else(|| panic!("no token {key}"))
            .1
    }

    #[tokio::test]
    async fn a_telemetry_event_sets_the_tokens_of_the_job() {
        let step = Step::emitting(
            success_with(""),
            vec![telemetry(
                json!({"context_used": 1200, "context_window": 8000, "input": 100, "output": 40}),
            )],
        );
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(token(&ran, "context_used"), Some(1200));
        assert_eq!(token(&ran, "context_window"), Some(8000));
        assert_eq!(token(&ran, "input"), Some(100));
        assert_eq!(token(&ran, "output"), Some(40));
    }

    #[tokio::test]
    async fn a_context_invalidation_stores_null_and_keeps_the_consumption() {
        let step = Step::emitting(
            success_with(""),
            vec![
                telemetry(
                    json!({"context_used": 1060, "context_window": 64000, "input": 100, "output": 20}),
                ),
                telemetry(
                    json!({"context_used": null, "context_window": 64000, "input": 100, "output": 20}),
                ),
            ],
        );
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(token(&ran, "context_used"), None);
        assert_eq!(token(&ran, "context_window"), Some(64000));
        assert_eq!(token(&ran, "input"), Some(100));
        assert_eq!(token(&ran, "output"), Some(20));
    }

    #[tokio::test]
    async fn a_failed_job_keeps_the_partial_telemetry() {
        let crashed = DriverResult::new(
            DriverOutcome::TargetFatal,
            "",
            "",
            "target crashed",
            "crashed",
        );
        let step = Step::emitting(
            crashed,
            vec![telemetry(
                json!({"context_used": 3000, "context_window": 8000, "input": 180, "output": 50}),
            )],
        );
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(token(&ran, "context_used"), Some(3000));
        assert_eq!(token(&ran, "input"), Some(180));
    }

    #[tokio::test]
    async fn telemetry_carries_cumulative_totals_with_the_cache_fields() {
        let step = Step::emitting(
            success_with(""),
            vec![telemetry(
                json!({"input": 500, "output": 200, "cache_read": 50}),
            )],
        );
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(token(&ran, "input"), Some(500));
        assert_eq!(token(&ran, "output"), Some(200));
        assert_eq!(token(&ran, "cache_read"), Some(50));
    }

    #[tokio::test]
    async fn a_resumed_session_does_not_count_its_history_as_later_consumption() {
        let steps = vec![
            Step::emitting(
                success_with("shared-session-123"),
                vec![telemetry(json!({"input": 500, "output": 200}))],
            ),
            Step::emitting(
                success_with("shared-session-123"),
                vec![telemetry(json!({"input": 150, "output": 60}))],
            ),
        ];
        let drivers = ScriptedDrivers::new(steps);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;

        let first = fixture.run(fixture.session_request("feature")).await;
        let second = fixture.run(fixture.session_request("feature")).await;

        assert_eq!(
            (token(&first, "input"), token(&first, "output")),
            (Some(500), Some(200))
        );
        assert_eq!(
            (token(&second, "input"), token(&second, "output")),
            (Some(150), Some(60))
        );
        assert_eq!(drivers.call(1).1, "shared-session-123");
    }

    #[tokio::test]
    async fn streamed_telemetry_is_not_counted_twice_with_the_returned_tokens() {
        let mut result = success_with("sess-1");
        result.tokens = TokenSnapshot {
            context_used: Some(125),
            context_window: Some(128_000),
            input: Some(100),
            output: Some(25),
            cache_read: Some(10),
            cache_write: None,
        };
        let step = Step::emitting(
            result,
            vec![
                telemetry(json!({"input": 100, "output": 25, "cache_read": 10})),
                telemetry(
                    json!({"context_used": 125, "context_window": 128_000, "input": 100, "output": 25, "cache_read": 10}),
                ),
            ],
        );
        let fixture = Fixture::new(
            ScriptedDrivers::new(vec![step]),
            vec![target_with("t_stream", "codex")],
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(token(&ran, "input"), Some(100));
        assert_eq!(token(&ran, "output"), Some(25));
        assert_eq!(token(&ran, "context_used"), Some(125));
    }

    #[tokio::test]
    async fn the_consumption_of_every_attempt_adds_up_across_a_retry() {
        let snapshot = |used, input, output, cache_read| TokenSnapshot {
            context_used: Some(used),
            context_window: Some(128_000),
            input: Some(input),
            output: Some(output),
            cache_read: Some(cache_read),
            cache_write: None,
        };
        let mut first =
            DriverResult::new(DriverOutcome::Retryable, "", "", "rate limit", "rate_limit");
        first.tokens = snapshot(120, 100, 20, 5);
        let mut second = success_with("sess-ok");
        second.tokens = snapshot(180, 150, 30, 10);
        let mut retrying = target_with("t_retry", "codex");
        retrying.retry = RetryPolicy {
            attempts: 1,
            codes: vec![s("rate_limit")],
            patterns: Vec::new(),
        };
        let fixture = Fixture::new(ScriptedDrivers::of(vec![first, second]), vec![retrying]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(token(&ran, "input"), Some(250));
        assert_eq!(token(&ran, "output"), Some(50));
        assert_eq!(token(&ran, "cache_read"), Some(15));
    }

    // The stream log, the resume rules and the retry policy.

    async fn stream_rows(fixture: &Fixture, job_id: &str) -> Vec<Value> {
        std::fs::read_to_string(fixture.database().stream_path(job_id))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn finished_rows(rows: &[Value]) -> Vec<&Value> {
        rows.iter()
            .filter(|row| row["kind"] == "attempt.finished")
            .collect()
    }

    fn delta(entity: &str, text: &str) -> Value {
        json!({"kind": "assistant.text.delta", "entity_id": entity, "data": {"text": text}})
    }

    #[tokio::test]
    async fn accepted_events_are_written_before_the_attempt_finished_row() {
        let result = DriverResult::new(
            DriverOutcome::Success,
            "sess-1",
            "streaming content",
            "",
            "",
        );
        let step = Step::emitting(result, vec![delta("msg-1", "streaming content")]);
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let delta_at = rows
            .iter()
            .position(|row| {
                row["kind"] == "assistant.text.delta" && row["data"]["text"] == "streaming content"
            })
            .expect("the delta row");
        let finished_at = rows
            .iter()
            .position(|row| row["kind"] == "attempt.finished")
            .expect("the finished row");
        assert!(delta_at < finished_at, "{rows:?}");
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["attempt"], 1);
        assert_eq!(finished[0]["data"]["status"], "succeeded");
        assert_eq!(finished[0]["data"]["outcome"], "SUCCESS");
        assert_eq!(finished[0]["data"]["error_code"], "");
        assert_eq!(ran.job.result.text, "streaming content");
    }

    #[tokio::test]
    async fn a_cancel_during_a_successful_call_records_a_cancelled_attempt_finished_row() {
        let cancel = CancelToken::new();
        let racing = Step {
            events: vec![delta("msg-1", "streaming content")],
            respond: Some({
                let cancel = cancel.clone();
                Arc::new(move |_request| {
                    cancel.cancel();
                    success_with("sess-1")
                })
            }),
            ..Step::new(ok())
        };
        let fixture =
            Fixture::new(ScriptedDrivers::new(vec![racing]), vec![target("primary")]).await;
        let job_id = fixture.submit_job(fixture.request()).await;

        let outcome = run_job_with(&fixture.ctx, &job_id, &cancel).await;
        let ran = fixture.ran(job_id, outcome).await;

        assert!(
            ["cancelled", "interrupted"].contains(&ran.state().as_str()),
            "{}",
            ran.state()
        );
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["data"]["status"], "cancelled");
        assert_eq!(finished[0]["data"]["outcome"], "CANCELLED");
    }

    #[tokio::test]
    async fn a_single_failed_attempt_is_recorded_under_attempt_one() {
        let failure = DriverResult::new(
            DriverOutcome::Retryable,
            "",
            "",
            "first attempt failed",
            "backend_failure",
        );
        let step = Step::emitting(failure, vec![delta("msg-1", "attempt-1")]);
        let fixture = Fixture::new(
            ScriptedDrivers::new(vec![step, Step::new(ok())]),
            vec![target("primary")],
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let deltas: Vec<&Value> = rows
            .iter()
            .filter(|row| row["attempt"] == 1 && row["kind"] == "assistant.text.delta")
            .collect();
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0]["data"]["text"], "attempt-1");
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["attempt"], 1);
        assert_eq!(finished[0]["data"]["status"], "failed");
        assert_eq!(finished[0]["data"]["outcome"], "RETRYABLE");
        assert_eq!(finished[0]["data"]["error_code"], "backend_failure");
    }

    #[tokio::test]
    async fn a_request_failure_result_is_recorded_once_and_is_not_retried() {
        let failure = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "driver crash",
            "execution_error",
        );
        let step = Step::emitting(failure, vec![delta("msg-1", "attempt-1")]);
        let fixture = Fixture::new(
            ScriptedDrivers::new(vec![step, Step::new(ok())]),
            vec![codex("primary", "configured-model")],
        )
        .await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(
            ran.job.result.failure_kind.as_deref(),
            Some("request_fatal")
        );
        assert_eq!(ran.job.result.model.as_deref(), Some("configured-model"));
        assert!(ran.job.result.duration_ms.is_some());
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["attempt"], 1);
        assert_eq!(finished[0]["data"]["status"], "failed");
        assert_eq!(finished[0]["data"]["outcome"], "REQUEST_FATAL");
        assert_eq!(finished[0]["data"]["error_code"], "execution_error");
    }

    #[tokio::test]
    async fn the_stream_log_holds_only_the_accepted_events() {
        let secrets = [
            "FORBIDDEN_PROMPT_SECRET_ABC123",
            "FORBIDDEN_THINKING_DELTA_XYZ789",
            "FORBIDDEN_TOOL_ARG_SSH_KEY_999",
            "FORBIDDEN_TOOL_RESULT_HASH_555",
            "FORBIDDEN_BASH_CMD_LINE_777",
            "FORBIDDEN_DIAGNOSTIC_TRACE_333",
            "FORBIDDEN_ENV_VARIABLE_222",
            "FORBIDDEN_SUBAGENT_TRANSCRIPT_111",
        ];
        let step = Step::emitting(
            DriverResult::new(
                DriverOutcome::Success,
                "sess-clean",
                "Safe verified response.",
                "",
                "",
            ),
            vec![
                delta("safe-msg", "Safe verified response."),
                json!({"kind": "tool.started", "entity_id": "tool-1", "data": {"tool": "read"}}),
                json!({"kind": "tool.completed", "entity_id": "tool-1", "data": {"status": "completed"}}),
            ],
        );
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("primary")]).await;

        let ran = fixture
            .run(SubmitRequest {
                prompt: format!("run with {}", secrets[0]),
                ..fixture.request()
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.job.result.text, "Safe verified response.");
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let kinds: Vec<&str> = rows.iter().filter_map(|row| row["kind"].as_str()).collect();
        assert!(kinds.contains(&"tool.started"), "{kinds:?}");
        assert!(kinds.contains(&"tool.completed"), "{kinds:?}");
        let raw = serde_json::to_string(&rows).unwrap();
        for secret in secrets {
            assert!(!raw.contains(secret), "{secret}");
        }
    }

    // The resume cases.

    #[tokio::test]
    async fn a_resumed_context_overflow_starts_one_fresh_session_with_the_same_prompt() {
        let overflowing = DriverResult::new(
            DriverOutcome::Retryable,
            "old-sess-1",
            "",
            "context length exceeded",
            "context_overflow",
        );
        let drivers = ScriptedDrivers::of(vec![overflowing, success_with("fresh-sess")]);
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;
        fixture.store_session("feature", "old-sess-1").await;

        let ran = fixture
            .run(SubmitRequest {
                prompt: s("turn 2 prompt"),
                ..fixture.session_request("feature")
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(
            drivers.calls(),
            pairs(&[("primary", "old-sess-1"), ("primary", "")])
        );
        assert_eq!(drivers.prompts(), ["turn 2 prompt", "turn 2 prompt"]);
        assert_eq!(stored(&fixture, "feature", &key).await, "fresh-sess");
    }

    fn overflow_of_the_old_session() -> DriverResult {
        DriverResult::new(
            DriverOutcome::Retryable,
            "old-sess-1",
            "",
            "context length exceeded",
            "context_overflow",
        )
    }

    #[tokio::test]
    async fn a_resumed_failure_after_tool_activity_is_not_rerun() {
        let drivers = ScriptedDrivers::new(vec![
            Step::tool(overflow_of_the_old_session()),
            Step::new(success_with("should-not-run")),
        ]);
        let primary = target("primary");
        let key = target_execution_key(&primary);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;
        fixture.store_session("feature", "old-sess-1").await;

        let ran = fixture
            .run(SubmitRequest {
                prompt: s("turn 2 prompt"),
                ..fixture.session_request("feature")
            })
            .await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(
            ran.job.result.failure_kind.as_deref(),
            Some("context_overflow")
        );
        assert_eq!(drivers.calls().len(), 1);
        let safe: Vec<Option<i64>> = ran.rows.iter().map(|row| row.4).collect();
        assert_eq!(safe, [Some(0)]);
        assert_eq!(stored(&fixture, "feature", &key).await, "old-sess-1");
    }

    #[tokio::test]
    async fn a_sessionless_job_sends_its_prompt_without_history() {
        let silent = |text: &str| DriverResult::new(DriverOutcome::Success, "", text, "", "");
        let drivers = ScriptedDrivers::of(vec![silent("first answer"), silent("second answer")]);
        let fixture = Fixture::new(drivers.clone(), vec![target("primary")]).await;

        for prompt in ["first prompt", "second prompt"] {
            let ran = fixture
                .run(SubmitRequest {
                    prompt: s(prompt),
                    ..fixture.session_request("feature")
                })
                .await;
            assert_eq!(ran.state(), "succeeded");
        }

        assert_eq!(drivers.calls(), pairs(&[("primary", ""), ("primary", "")]));
        assert_eq!(drivers.prompts(), ["first prompt", "second prompt"]);
    }

    #[tokio::test]
    async fn tool_activity_on_a_resumed_call_blocks_the_fresh_session_and_the_failover() {
        let drivers = ScriptedDrivers::new(vec![
            Step::tool(overflow_of_the_old_session()),
            Step::new(success_with("should-not-run")),
        ]);
        let (primary, secondary) = (codex("primary", ""), codex("secondary", ""));
        let key = target_execution_key(&primary);
        let fixture = Fixture::new(drivers.clone(), vec![primary, secondary]).await;
        fixture.store_session("feature", "old-sess-1").await;

        let ran = fixture
            .run(SubmitRequest {
                prompt: s("turn 2 prompt"),
                ..fixture.session_request("feature")
            })
            .await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(drivers.call_targets(), ["primary"]);
        assert_eq!(stored(&fixture, "feature", &key).await, "old-sess-1");
        assert_eq!(health(&fixture, &key).await.consecutive_failures, 0);
    }

    // The retry policy.

    fn retrying(id: &str, attempts: u64, codes: &[&str], patterns: &[&str]) -> TargetConfig {
        let mut target = codex(id, "");
        target.retry = RetryPolicy {
            attempts,
            codes: codes.iter().map(|code| s(code)).collect(),
            patterns: patterns.iter().map(|pattern| s(pattern)).collect(),
        };
        target
    }

    fn retryable(error: &str, code: &str) -> DriverResult {
        DriverResult::new(DriverOutcome::Retryable, "", "", error, code)
    }

    #[tokio::test]
    async fn a_target_whose_circuit_is_open_is_skipped_as_the_first_target() {
        let (blocked, available) = (codex("blocked", ""), codex("available", ""));
        let fixture = Fixture::new(
            ScriptedDrivers::of(vec![ok()]),
            vec![blocked.clone(), available],
        )
        .await;
        fixture.open_circuit(&blocked).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "available")]));
    }

    #[tokio::test]
    async fn a_retry_pattern_matches_the_error_text_without_case() {
        let primary = retrying("t_match", 2, &["rate_limit"], &["overloaded"]);
        let drivers = ScriptedDrivers::of(vec![
            retryable("Server is OverLoaded right now", "other_code"),
            success_with("success on retry 2"),
        ]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(drivers.calls().len(), 2);
        assert_eq!(ran.reasons(), ["initial", "retry"]);
    }

    #[tokio::test]
    async fn an_error_that_matches_no_code_or_pattern_is_not_retried() {
        let primary = retrying("t_match", 2, &["rate_limit"], &["overloaded"]);
        let drivers = ScriptedDrivers::of(vec![
            retryable("unmatched message", "unmatched_code"),
            success_with("should not run"),
        ]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(drivers.calls().len(), 1);
    }

    #[tokio::test]
    async fn the_retry_attempts_of_the_policy_bound_the_calls_on_one_target() {
        for (attempts, calls) in [(2_u64, 3_usize), (9, 10)] {
            let primary = retrying("primary", attempts, &["rate_limit"], &[]);
            let mut script: Vec<DriverResult> = (0..12)
                .map(|n| retryable(&format!("transient {n}"), "rate_limit"))
                .collect();
            script.push(success_with("should not be reached"));
            let drivers = ScriptedDrivers::of(script);
            let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "failed", "{attempts}");
            assert_eq!(drivers.calls().len(), calls, "{attempts}");
            assert_eq!(
                ran.job.result.failure_kind.as_deref(),
                Some("transient"),
                "{attempts}"
            );
        }
    }

    #[tokio::test]
    async fn a_request_failure_with_an_unlisted_code_is_not_retried() {
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let bad = DriverResult::new(
            DriverOutcome::RequestFatal,
            "",
            "",
            "bad request",
            "invalid_request",
        );
        let drivers = ScriptedDrivers::of(vec![bad, success_with("should not run")]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(drivers.calls().len(), 1);
    }

    #[tokio::test]
    async fn a_listed_error_code_retries_whatever_the_outcome_is() {
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let dead = DriverResult::new(
            DriverOutcome::TargetFatal,
            "",
            "",
            "backend dead",
            "rate_limit",
        );
        let drivers = ScriptedDrivers::of(vec![dead, success_with("sid")]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(drivers.calls().len(), 2);
    }

    #[tokio::test]
    async fn each_retry_attempt_owns_its_probe_and_capacity_and_the_final_result_sets_the_health() {
        let primary = retrying("primary", 1, &["rate_limit"], &[]);
        let drivers = ScriptedDrivers::of(vec![transient(), success_with("recovered")]);
        let targets = vec![primary.clone()];
        let fixture = Fixture::build(
            drivers.clone(),
            |home| {
                let mut config = config_for(home, targets);
                config.breaker_failure_threshold = 1;
                config
            },
            RunnerOptions::default(),
        )
        .await;
        let key = half_open(&fixture, &primary, 1, 60).await;
        let probes: Arc<Mutex<Vec<String>>> = Arc::default();
        {
            let (database, key, probes) = (fixture.database().clone(), key.clone(), probes.clone());
            drivers.set_after(Arc::new(move |_target| {
                let (database, key, probes) = (database.clone(), key.clone(), probes.clone());
                Box::pin(async move {
                    let owner = database.target_health(&key).await.unwrap().probe_job_id;
                    probes.lock().unwrap().push(owner);
                })
            }));
        }
        let job_id = fixture.submit_job(fixture.request()).await;

        let outcome = run_job(&fixture.ctx, &job_id).await;
        let ran = fixture.ran(job_id.clone(), outcome).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(*probes.lock().unwrap(), [job_id.clone(), job_id]);
        assert_eq!(*drivers.active.lock().unwrap(), [1, 1]);
        let after = health(&fixture, &key).await;
        assert_eq!(after.probe_job_id, "");
        assert_eq!(after.consecutive_failures, 0);
        assert_eq!(after.circuit_open_until, "");
    }

    #[tokio::test]
    async fn streamed_telemetry_of_every_attempt_adds_up_across_a_retry() {
        let steps = vec![
            Step::emitting(
                retryable("rate limit", "rate_limit"),
                vec![telemetry(json!({"input": 100, "output": 20}))],
            ),
            Step::emitting(
                success_with("done"),
                vec![telemetry(json!({"input": 150, "output": 30}))],
            ),
        ];
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let fixture = Fixture::new(ScriptedDrivers::new(steps), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(token(&ran, "input"), Some(250));
        assert_eq!(token(&ran, "output"), Some(50));
    }

    #[tokio::test]
    async fn tool_activity_after_a_truncated_stream_blocks_the_retry() {
        let step = Step::emitting(
            retryable("transient error", "rate_limit"),
            vec![
                json!({"kind": "stream.truncated", "entity_id": "", "data": {"reason": "quota"}}),
                json!({"kind": "tool.started", "entity_id": "", "data": {"tool": "bash"}}),
            ],
        );
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let drivers = ScriptedDrivers::new(vec![step, Step::new(ok())]);
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(drivers.calls().len(), 1);
        assert_eq!(ran.job.result.failure_kind.as_deref(), Some("transient"));
    }

    #[tokio::test]
    async fn an_unknown_observation_blocks_the_retry() {
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let drivers = ScriptedDrivers::with_probe_fails(
            vec![
                Step::new(retryable("transient error", "rate_limit")),
                Step::new(ok()),
            ],
            &["primary"],
        );
        let fixture = Fixture::new(drivers.clone(), vec![primary]).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(drivers.calls().len(), 1);
    }

    /// A registry that counts its calls and can cancel a job as it issues the token of its Nth call.
    struct CountingAsk {
        issued: Mutex<u32>,
        revoked: Mutex<u32>,
        cancel_at: Option<(CancelToken, u32)>,
    }

    impl AskRegistry for CountingAsk {
        fn issue_token(
            &self,
            _job_id: &str,
            _timeout_s: u64,
            _started_at: f64,
            _attempt: Option<i64>,
        ) -> String {
            let mut issued = self.issued.lock().unwrap();
            *issued += 1;
            if let Some((cancel, at)) = &self.cancel_at
                && *issued == *at
            {
                cancel.cancel();
            }
            format!("token-{issued}")
        }

        fn revoke_token(&self, _job_id: &str) {
            *self.revoked.lock().unwrap() += 1;
        }
    }

    fn counting_ask(cancel_at: Option<(CancelToken, u32)>) -> Arc<CountingAsk> {
        Arc::new(CountingAsk {
            issued: Mutex::new(0),
            revoked: Mutex::new(0),
            cancel_at,
        })
    }

    async fn ask_fixture(
        drivers: Arc<ScriptedDrivers>,
        target: TargetConfig,
        ask: &Arc<CountingAsk>,
    ) -> Fixture {
        let options = RunnerOptions {
            ask_registry: Some(ask.clone()),
            ..RunnerOptions::default()
        };
        Fixture::build(drivers, |home| config_for(home, vec![target]), options).await
    }

    #[tokio::test]
    async fn sequential_retry_attempts_get_distinct_ask_tokens_finished_rows_and_the_session() {
        let primary = retrying("primary", 2, &["rate_limit"], &[]);
        let key = target_execution_key(&primary);
        let drivers = ScriptedDrivers::new(vec![
            Step::emitting(
                retryable("transient error", "rate_limit"),
                vec![
                    json!({"kind": "stream.message", "entity_id": "", "data": {"text": "attempt-1"}}),
                ],
            ),
            Step::emitting(
                success_with("sess-1"),
                vec![
                    json!({"kind": "stream.message", "entity_id": "", "data": {"text": "attempt-2"}}),
                ],
            ),
        ]);
        let ask = counting_ask(None);
        let fixture = ask_fixture(drivers.clone(), primary, &ask).await;

        let ran = fixture.run(fixture.session_request("worker")).await;

        assert_eq!(ran.state(), "succeeded");
        let tokens: Vec<String> = drivers
            .envs
            .lock()
            .unwrap()
            .iter()
            .map(|env| env_of(env, "REFRACT_ASK_TOKEN"))
            .collect();
        assert_eq!(tokens, ["token-1", "token-2"]);
        assert_eq!(
            (*ask.issued.lock().unwrap(), *ask.revoked.lock().unwrap()),
            (2, 2)
        );
        let rows = stream_rows(&fixture, &ran.job_id).await;
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 2);
        assert_eq!(finished[0]["attempt"], 1);
        assert_eq!(finished[0]["data"]["outcome"], "RETRYABLE");
        assert_eq!(finished[1]["attempt"], 2);
        assert_eq!(finished[1]["data"]["outcome"], "SUCCESS");
        assert_eq!(stored(&fixture, "worker", &key).await, "sess-1");
    }

    #[tokio::test]
    async fn a_cancel_during_the_setup_of_a_retry_prevents_the_driver_call() {
        let primary = retrying("primary", 1, &["rate_limit"], &[]);
        let cancel = CancelToken::new();
        let ask = counting_ask(Some((cancel.clone(), 2)));
        let drivers = ScriptedDrivers::of(vec![transient(), success_with("unexpected")]);
        let fixture = ask_fixture(drivers.clone(), primary, &ask).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();

        let result = fixture
            .ctx
            .executor
            .execute(ExecuteParams {
                job_id: job_id.clone(),
                project: fixture.project.clone(),
                agent: s("worker"),
                session: s("ctx"),
                plan,
                prompt: s("p"),
                cwd: checkout(&fixture),
                cancel,
                fresh: false,
                phase: None,
                session_key: None,
            })
            .await
            .unwrap();

        assert_eq!(drivers.calls().len(), 1);
        assert_eq!(result.result.outcome, DriverOutcome::Cancelled);
        assert_eq!(
            (*ask.issued.lock().unwrap(), *ask.revoked.lock().unwrap()),
            (2, 2)
        );
        assert_eq!(fixture.ctx.executor.pool.target_active("primary"), 0);
        let rows = stream_rows(&fixture, &job_id).await;
        let finished = finished_rows(&rows);
        assert_eq!(finished.len(), 2);
        assert_eq!(finished[1]["data"]["status"], "cancelled");
    }

    #[tokio::test]
    async fn a_stored_plan_keeps_its_target_settings_while_the_environment_follows_the_current_config()
     {
        let old_policy = RetryPolicy {
            attempts: 1,
            codes: vec![s("temporary")],
            patterns: Vec::new(),
        };
        let mut old = codex("primary", "");
        old.args = vec![s("--old-setting")];
        old.retry = old_policy.clone();
        old.env.insert(s("ROTATED_ENV"), s("SYNTHETIC_OLD_ENV"));
        let current_env = Arc::new(Mutex::new(s("SYNTHETIC_CURRENT_ENV")));
        let calls = Arc::new(AtomicU64Counter::default());
        let drivers = ScriptedDrivers::of(vec![retryable("temporary", "temporary"), ok()]);
        let fixture = env_fixture(
            drivers.clone(),
            old.clone(),
            binding("ROTATED_ENV", &current_env, &calls),
        )
        .await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let mut current = old.clone();
        current.backend = s("pi");
        current.args = vec![s("--new-setting")];
        current.max_concurrency = 4;
        current.retry = RetryPolicy::default();
        let mut current_config = fixture.config.clone();
        current_config.targets = vec![current];
        fixture
            .ctx
            .executor
            .pool
            .refresh_configuration(Arc::new(current_config));

        let outcome = run_job(&fixture.ctx, &job_id).await;
        let ran = fixture.ran(job_id.clone(), outcome).await;

        assert_eq!(ran.state(), "succeeded");
        let seen = drivers.targets.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        for target in &seen {
            assert_eq!(target.backend, "codex");
            assert_eq!(target.args, ["--old-setting"]);
            assert_eq!(target.max_concurrency, 1);
            assert_eq!(target.retry, old_policy);
        }
        for env in drivers.envs.lock().unwrap().iter() {
            assert_eq!(env_of(env, "ROTATED_ENV"), "SYNTHETIC_CURRENT_ENV");
        }
        let plan_json: String = fixture
            .database()
            .read(move |conn| {
                conn.query_row("SELECT plan_json FROM jobs WHERE id=?", [job_id], |row| {
                    row.get(0)
                })
            })
            .await
            .unwrap();
        assert!(!plan_json.contains("SYNTHETIC_"), "{plan_json}");
    }

    // ---- cost and turns, probe release ----

    #[tokio::test]
    async fn the_attempt_finished_row_carries_cost_and_turns_only_when_reported() {
        let base = json!({"status": "succeeded", "outcome": "SUCCESS", "error_code": ""});
        for (cost, turns) in [(Some(0.5), Some(3)), (Some(0.0), Some(0)), (None, None)] {
            let mut result = ok();
            result.cost_usd = cost;
            result.num_turns = turns;
            let fixture =
                Fixture::new(ScriptedDrivers::of(vec![result]), vec![target("primary")]).await;

            let ran = fixture.go().await;

            let mut expected = base.clone();
            if let (Some(cost), Some(turns)) = (cost, turns) {
                expected["cost_usd"] = json!(cost);
                expected["num_turns"] = json!(turns);
            }
            let rows = stream_rows(&fixture, &ran.job_id).await;
            let finished = finished_rows(&rows);
            assert_eq!(finished.len(), 1);
            assert_eq!(finished[0]["data"], expected);
        }
    }

    #[tokio::test]
    async fn a_cancel_during_the_capacity_wait_releases_the_claimed_probe() {
        let mut primary = target("primary");
        primary.max_concurrency = 1;
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Arc::new(Fixture::new(drivers.clone(), vec![primary.clone()]).await);
        let key = half_open(&fixture, &primary, 0, 77).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        let full = fixture
            .ctx
            .executor
            .pool
            .enter_capacity(&primary, &CancelToken::new())
            .await
            .unwrap();
        let cancel = CancelToken::new();
        let running = fixture.spawn_job(&job_id, &cancel);
        eventually(|| async { health(&fixture, &key).await.probe_job_id == job_id }).await;

        cancel.cancel();
        running.await.unwrap();

        assert_eq!(health(&fixture, &key).await.probe_job_id, "");
        assert!(drivers.calls().is_empty());
        drop(full);
        assert_eq!(fixture.ctx.executor.pool.target_active("primary"), 0);
    }

    #[tokio::test]
    async fn a_failing_session_read_releases_the_claimed_probe_and_takes_no_slot() {
        let primary = target("primary");
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![primary.clone()]).await;
        let key = half_open(&fixture, &primary, 1, 60).await;
        let job_id = fixture.submit_job(fixture.request()).await;
        fixture
            .database()
            .write(|tx| tx.execute_batch("ALTER TABLE backend_sessions RENAME TO broken_sessions"))
            .await
            .unwrap();

        let outcome = run_job(&fixture.ctx, &job_id).await;
        let ran = fixture.ran(job_id, outcome).await;

        assert_eq!(ran.state(), "failed");
        assert!(ran.job.result.error.contains("backend_sessions"));
        assert!(drivers.calls().is_empty());
        assert_eq!(health(&fixture, &key).await.probe_job_id, "");
        assert_eq!(fixture.ctx.executor.pool.target_active("primary"), 0);
    }
}
