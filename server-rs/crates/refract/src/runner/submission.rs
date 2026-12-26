//! Admission. It validates a request, plans it against the live
//! catalog, and writes the queued job row.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::config::catalog::{Catalog, CatalogError};
use crate::config::inspection::{config_error_action, sanitize_config_error};
use crate::config::models::{Config, is_valid_agent_name, py_strip};
use crate::config::reasoning::backend_reasoning_values;
use crate::models::{
    ApiError, ErrorCode, LIST_JOB_ID_ACTION, ProjectView, TERMINAL_STATES, UNKNOWN_JOB_MESSAGE,
};
use crate::runner::RunnerContext;
use crate::runner::agy_catalog::{
    AgyCatalog, ResolveError, ResolvedVariants, drop_missing_targets, load_catalog_or_unavailable,
    resolve_target_variants, review_identity,
};
use crate::runner::planning::{
    ExecutionPlan, PlanError, dumps_unicode, execution_plan_data, resolve_execution_plan,
    target_execution_key,
};
use crate::runner::stored_plan::{plan_target_identities, stored_reasoning, stored_review_of};
use crate::runner::targets::TargetPool;
use crate::runner::{api_error, now_micros, parse_iso_micros};
use crate::store::attempts::HOST_TARGET;
use crate::store::board_views::BoardView;
use crate::store::jobs::{NewHostJob, NewJob};
use crate::store::sessions::resolve_session_key;
use crate::store::{Database, Row, repr_str};

/// The job row that `submit` returns.
pub type JobRecord = Row;

pub const COPYABLE_STATES: [&str; 4] = ["succeeded", "failed", "cancelled", "interrupted"];
pub const HOST_ROLES: [&str; 2] = ["worker", "review"];
const MAX_HOST_MODEL_BYTES: usize = 128;
pub const HOST_BACKEND: &str = "claude";
/// `store.sessions` builds `<session>:phase:<N>` and `<session>:phase:*`. A caller session with this marker would
/// share them.
pub const PHASE_SESSION_MARKER: &str = ":phase:";
/// The most job IDs that one wait or one `review_of` takes.
pub const MAX_WAIT_JOBS: usize = 16;

fn invalid_request(message: impl Into<String>, next_action: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message).with_next_action(next_action)
}

/// The stripped agent and prompt of a request.
pub fn validate_agent_request(
    agent_name: &str,
    prompt: &str,
) -> Result<(String, String), ApiError> {
    let agent = py_strip(agent_name);
    if !is_valid_agent_name(agent) {
        return Err(invalid_request(
            format!("Invalid agent name {}", repr_str(agent_name)),
            "Correct the agent or prompt and call submit again.",
        ));
    }
    let resolved_prompt = py_strip(prompt);
    if resolved_prompt.is_empty() {
        return Err(invalid_request(
            "Prompt must contain text",
            "Correct the agent or prompt and call submit again.",
        ));
    }
    Ok((agent.to_owned(), resolved_prompt.to_owned()))
}

/// The stripped session. A session with the marker that `phase_session` adds to board phase jobs is rejected.
pub fn validate_session(session: &str) -> Result<String, ApiError> {
    let name = py_strip(session);
    if name.contains(PHASE_SESSION_MARKER) {
        return Err(invalid_request(
            format!(
                "Session {} contains {}, which Refract reserves for board phase jobs.",
                repr_str(name),
                repr_str(PHASE_SESSION_MARKER)
            ),
            format!(
                "Pass a session name that does not contain {}, then call submit again.",
                repr_str(PHASE_SESSION_MARKER)
            ),
        ));
    }
    Ok(name.to_owned())
}

/// The validated job IDs. Empty is allowed, else 1 to `MAX_WAIT_JOBS` distinct non-empty IDs.
pub fn validate_review_of(review_of: &[String]) -> Result<Vec<String>, ApiError> {
    if review_of.is_empty() {
        return Ok(Vec::new());
    }
    let mut seen = std::collections::HashSet::new();
    if review_of.len() > MAX_WAIT_JOBS
        || review_of.iter().any(|item| py_strip(item).is_empty())
        || !review_of.iter().all(|item| seen.insert(item.as_str()))
    {
        return Err(invalid_request(
            format!("review_of takes between 1 and {MAX_WAIT_JOBS} distinct non-empty job IDs."),
            format!("Pass 1 to {MAX_WAIT_JOBS} distinct job IDs in review_of."),
        ));
    }
    Ok(review_of.to_vec())
}

fn has_pi_reasoning_suffix(model: &str) -> bool {
    model.rsplit_once(':').is_some_and(|(_, suffix)| {
        backend_reasoning_values("pi").is_some_and(|values| values.contains(&suffix))
    })
}

fn validate_reasoning(
    plan: &ExecutionPlan,
    override_value: &str,
    agy_catalog: Option<&AgyCatalog>,
) -> Result<ResolvedVariants, ResolveError> {
    let mut agy_pending: Vec<(String, String, String)> = Vec::new();
    for target in &plan.targets {
        let effective = if target.backend == "agy" && override_value.is_empty() {
            target.reasoning.as_str()
        } else {
            override_value
        };
        if effective.is_empty() {
            continue;
        }
        let valid = backend_reasoning_values(&target.backend).unwrap_or(&[]);
        if !valid.contains(&effective) {
            let listed = valid.join(", ");
            let model_note = if target.backend == "agy" {
                format!(", model {}", repr_str(&target.model))
            } else {
                String::new()
            };
            return Err(ResolveError::Api(invalid_request(
                format!(
                    "Invalid reasoning {} for target {} (backend {}{model_note}); valid values: {listed}.",
                    repr_str(effective),
                    repr_str(&target.id),
                    target.backend
                ),
                "Pick one of the listed reasoning values or choose another profile.",
            )));
        }
        if target.backend == "agy" {
            agy_pending.push((
                target.id.clone(),
                target.model.clone(),
                effective.to_owned(),
            ));
        } else if target.backend == "pi" && has_pi_reasoning_suffix(&target.model) {
            return Err(ResolveError::Api(invalid_request(
                format!(
                    "Reasoning override {} conflicts with pi target {} whose model {} already carries a reasoning suffix.",
                    repr_str(override_value),
                    repr_str(&target.id),
                    repr_str(&target.model)
                ),
                "Remove reasoning, remove the model suffix, or choose another profile.",
            )));
        }
    }
    resolve_target_variants(&agy_pending, agy_catalog)
}

/// The API error of a planning failure.
pub fn plan_error(error: &PlanError) -> ApiError {
    match error {
        PlanError::Config {
            message,
            next_action,
        } => ApiError::new(ErrorCode::ConfigInvalid, message.clone())
            .with_next_action(next_action.clone()),
        PlanError::Unrouted(message) => ApiError::new(ErrorCode::AgentUnrouted, message.clone())
            .with_next_action("Choose another profile, or add the agent to the profile."),
        PlanError::Load(error) => {
            ApiError::new(ErrorCode::ConfigInvalid, sanitize_config_error(error))
                .with_next_action(config_error_action(error))
        }
        PlanError::Invalid(message) => {
            let unknown = message.contains("Unknown profile");
            let (code, action) = if unknown {
                (
                    ErrorCode::UnknownProfile,
                    "Call list and choose an available profile.",
                )
            } else {
                (
                    ErrorCode::ConfigInvalid,
                    "Fix the project configuration in .refract/config.toml.",
                )
            };
            ApiError::new(code, sanitize_config_error(message)).with_next_action(action)
        }
    }
}

/// What one admission failure can be: an API error, or a planning failure that `plan_error` converts.
enum AdmitError {
    Api(ApiError),
    Plan(PlanError),
    NeedsCatalog,
}

impl From<ApiError> for AdmitError {
    fn from(error: ApiError) -> Self {
        AdmitError::Api(error)
    }
}

impl From<PlanError> for AdmitError {
    fn from(error: PlanError) -> Self {
        AdmitError::Plan(error)
    }
}

impl From<ResolveError> for AdmitError {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Api(error) => AdmitError::Api(error),
            ResolveError::NeedsCatalog => AdmitError::NeedsCatalog,
        }
    }
}

impl From<crate::store::StoreError> for AdmitError {
    fn from(error: crate::store::StoreError) -> Self {
        AdmitError::Api(api_error(error))
    }
}

impl From<AdmitError> for ApiError {
    fn from(error: AdmitError) -> Self {
        match error {
            AdmitError::Api(error) => error,
            AdmitError::Plan(error) => plan_error(&error),
            AdmitError::NeedsCatalog => ApiError::new(
                ErrorCode::TargetsUnavailable,
                "The agy model catalog changed while it was read.",
            )
            .with_retry_after(60),
        }
    }
}

/// What a plugin hook sends to open a host job.
#[derive(Clone, Debug, Default)]
pub struct HostOpen {
    pub path: String,
    /// The slug of the plan board.
    pub plan: String,
    pub phase: i64,
    /// `worker` or `review`.
    pub role: String,
    pub agent: String,
    /// The model alias of the host. It can be empty.
    pub model: String,
    pub prompt: String,
    pub session_id: String,
    /// The session transcript, or empty.
    pub transcript_path: String,
}

/// The parameters of one admission.
#[derive(Clone, Debug, Default)]
pub struct SubmitRequest {
    pub project_id: String,
    pub agent: String,
    pub prompt: String,
    pub session: String,
    pub profile: String,
    pub fresh: bool,
    pub from_job: String,
    pub target: String,
    pub after: String,
    pub review_of: Vec<String>,
    pub reasoning: String,
    pub next_target: String,
    pub phase: Option<i64>,
    pub session_key: Option<String>,
    /// The ID of the new job. A new ID is made when it is empty.
    pub job_id: String,
    /// For a copy: the `fresh` value that replaces the stored one. `None` keeps the stored value.
    pub copy_fresh: Option<bool>,
    /// For a copy: the reasoning that replaces the stored one. `None` keeps the stored value.
    pub copy_reasoning: Option<String>,
}

impl SubmitRequest {
    /// A request with the required fields. Every option is unset.
    pub fn new(
        project_id: impl Into<String>,
        agent: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            agent: agent.into(),
            prompt: prompt.into(),
            ..Self::default()
        }
    }
}

/// Admission: it validates a request, plans it against the live catalog, and writes the queued job row.
pub struct Admission {
    pub database: Arc<Database>,
    pub catalogs: Arc<Mutex<Catalog>>,
    /// The runtime lock. One critical section runs from the closing check to the job row, so that
    /// `shutdown_if_idle` can never latch between admission and `create_job`.
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub is_closing: Arc<AtomicBool>,
    pub is_restoring: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Admission {
    pub fn new(
        database: Arc<Database>,
        catalogs: Arc<Mutex<Catalog>>,
        lock: Arc<tokio::sync::Mutex<()>>,
        is_closing: Arc<AtomicBool>,
    ) -> Self {
        Self {
            database,
            catalogs,
            lock,
            is_closing,
            is_restoring: Arc::new(|_| false),
        }
    }

    fn lock_catalogs(&self) -> std::sync::MutexGuard<'_, Catalog> {
        self.catalogs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write the queued job row inside one critical section. Return the project, the agent, and the profile.
    pub async fn prepare(
        &self,
        request: &SubmitRequest,
    ) -> Result<(ProjectView, String, String), ApiError> {
        self.run_with_catalog(request, true).await
    }

    /// The same as `prepare`, but the lock covers the planning only.
    pub async fn admit(
        &self,
        request: &SubmitRequest,
    ) -> Result<(ProjectView, String, String), ApiError> {
        self.run_with_catalog(request, false).await
    }

    async fn run_with_catalog(
        &self,
        request: &SubmitRequest,
        hold_all: bool,
    ) -> Result<(ProjectView, String, String), ApiError> {
        match self.admit_once(request, None, hold_all).await {
            Err(AdmitError::NeedsCatalog) => {
                let catalog = tokio::task::spawn_blocking(load_catalog_or_unavailable)
                    .await
                    .map_err(|error| ApiError::internal(error.to_string()))??;
                self.admit_once(request, Some(&catalog), hold_all)
                    .await
                    .map_err(ApiError::from)
            }
            other => other.map_err(ApiError::from),
        }
    }

    async fn admit_once(
        &self,
        request: &SubmitRequest,
        agy_catalog: Option<&AgyCatalog>,
        hold_all: bool,
    ) -> Result<(ProjectView, String, String), AdmitError> {
        let outer = if hold_all {
            Some(self.lock.lock().await)
        } else {
            None
        };
        let result = self.admit_locked(request, agy_catalog, hold_all).await;
        drop(outer);
        result
    }

    /// Write the queued job row; a copy (`from_job`) stores the `session_key` of its source unchanged.
    async fn admit_locked(
        &self,
        request: &SubmitRequest,
        agy_catalog: Option<&AgyCatalog>,
        hold_all: bool,
    ) -> Result<(ProjectView, String, String), AdmitError> {
        let project = self.open_project(&request.project_id).await?;
        let (agent, resolved_prompt) = validate_agent_request(&request.agent, &request.prompt)?;
        let review_ids = validate_review_of(&request.review_of)?;
        let session = validate_session(&request.session)?;
        let board = match request.phase {
            None => None,
            Some(phase) => Some(
                self.board_phase(
                    &project.id,
                    if session.is_empty() { &agent } else { &session },
                    phase,
                )
                .await?,
            ),
        };
        let board_id = board.as_ref().map(|board| board.id.clone());
        let session_key = if request.from_job.is_empty() {
            board
                .as_ref()
                .and_then(|board| resolve_session_key(&board.slug, request.phase, &board.state))
        } else {
            request.session_key.clone()
        };
        let (plan, selected_profile) = {
            let inner = if hold_all {
                None
            } else {
                Some(self.lock.lock().await)
            };
            let planned = self
                .plan_job(request, &project, &agent, &review_ids, agy_catalog)
                .await;
            drop(inner);
            planned?
        };
        let plan_json = dumps_unicode(&execution_plan_data(&plan));
        self.database
            .create_job(NewJob {
                job_id: request.job_id.clone(),
                project_id: project.id.clone(),
                agent: plan.agent.clone(),
                profile: selected_profile.clone(),
                prompt: resolved_prompt,
                plan_json,
                session: if session.is_empty() {
                    plan.agent.clone()
                } else {
                    session
                },
                fresh: request.fresh,
                from_job: request.from_job.clone(),
                target_pin: String::new(),
                board_id,
                phase: request.phase,
                session_key,
            })
            .await
            .map_err(api_error)?;
        Ok((project, plan.agent, selected_profile))
    }

    async fn plan_job(
        &self,
        request: &SubmitRequest,
        project: &ProjectView,
        agent: &str,
        review_ids: &[String],
        agy_catalog: Option<&AgyCatalog>,
    ) -> Result<(ExecutionPlan, String), AdmitError> {
        let catalog: Arc<Config> = {
            let mut catalogs = self.lock_catalogs();
            let base = catalogs.reload_locked().map_err(PlanError::from)?;
            match catalogs.project_catalog(Path::new(&project.root), &base) {
                Ok(catalog) => catalog,
                Err(CatalogError::Config(error)) => return Err(PlanError::Load(error).into()),
                Err(CatalogError::Message(message)) => {
                    return Err(PlanError::Invalid(message).into());
                }
            }
        };
        let profile = py_strip(&request.profile);
        let selected_profile = if profile.is_empty() {
            catalog.default_profile.clone()
        } else {
            profile.to_owned()
        };
        let mut plan = resolve_execution_plan(agent, &catalog, &selected_profile)?;
        if !review_ids.is_empty() {
            plan = self.exclude_review_targets(plan, review_ids).await?;
        }
        if !request.from_job.is_empty() {
            plan = self
                .pin_target(
                    plan,
                    &selected_profile,
                    &request.target,
                    &request.after,
                    &request.next_target,
                )
                .await?;
        }
        let override_value = if !request.from_job.is_empty() || !request.reasoning.is_empty() {
            request.reasoning.clone()
        } else {
            plan.selection.reasoning.clone()
        };
        let (variants, missing) = validate_reasoning(&plan, &override_value, agy_catalog)?;
        let model_overrides: IndexMap<String, String> = plan
            .targets
            .iter()
            .filter_map(|target| {
                variants
                    .get(&target.id)
                    .map(|variant| (target.id.clone(), variant.clone()))
            })
            .collect();
        if !missing.is_empty() {
            let remaining =
                drop_missing_targets(plan.targets.clone(), &missing, agy_catalog, |target| {
                    (target.id.clone(), target.model.clone())
                })?;
            plan.selection.targets = remaining.iter().map(|target| target.id.clone()).collect();
            plan.environment_targets
                .retain(|value| !missing.contains(value));
            plan.targets = remaining;
        }
        if override_value != plan.selection.reasoning || !model_overrides.is_empty() {
            plan.selection.reasoning = override_value;
            plan.model_overrides = model_overrides;
        }
        self.ensure_candidates_available(&plan).await?;
        Ok((plan, selected_profile))
    }

    /// The registered project. It fails while the daemon is stopping or a checkpoint restore runs in it.
    async fn open_project(&self, project_id: &str) -> Result<ProjectView, ApiError> {
        if self.is_closing.load(Ordering::SeqCst) {
            return Err(
                ApiError::new(ErrorCode::DaemonStopping, "The daemon is stopping.")
                    .with_next_action("Wait, then call submit again."),
            );
        }
        let Some(project) = self.database.project(project_id).await.map_err(api_error)? else {
            return Err(
                ApiError::new(ErrorCode::UnknownProject, "Project is not registered.")
                    .with_next_action("Call submit with a path inside a Git repository."),
            );
        };
        if (self.is_restoring)(&project.id) {
            return Err(ApiError::new(
                ErrorCode::InvalidState,
                "A checkpoint restore is running in this project.",
            )
            .with_next_action("Wait for the restore to finish, then call submit again."));
        }
        Ok(project)
    }

    /// Write a running host job, its attempt 1, its plan entry, and its phase row in one transaction. Return the
    /// attempt ID.
    ///
    /// A host job skips profile routing, target health, and circuit checks. It shares the shutdown and restore
    /// guards and the board phase check with `submit`.
    pub async fn open_host(
        &self,
        job_id: &str,
        project_id: &str,
        host: &HostOpen,
    ) -> Result<i64, ApiError> {
        let (role, agent) = (host.role.as_str(), host.agent.as_str());
        let (model, prompt) = (py_strip(&host.model), py_strip(&host.prompt));
        let named = !agent.is_empty()
            && agent.len() <= 64
            && agent
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        let bad = [
            ("role", !HOST_ROLES.contains(&role)),
            ("agent", !named),
            (
                "model",
                model.len() > MAX_HOST_MODEL_BYTES || model.chars().any(char::is_control),
            ),
            ("prompt", prompt.is_empty()),
        ]
        .into_iter()
        .find_map(|(name, bad)| bad.then_some(name));
        if let Some(name) = bad {
            return Err(invalid_request(
                format!("Invalid {name} for a host job."),
                "Pass role worker or review, an agent name, a short model, and a non-blank prompt.",
            ));
        }
        let plan = json!({
            "profile": "host",
            "agent": agent,
            "selection": {"targets": [HOST_TARGET], "timeout_s": 0, "reasoning": ""},
            "targets": [{"id": HOST_TARGET, "backend": HOST_BACKEND, "model": model}],
        });
        let _guard = self.lock.lock().await;
        let project = self.open_project(project_id).await?;
        let slug = py_strip(&host.plan);
        let board_id = self.board_phase(&project.id, slug, host.phase).await?.id;
        self.database
            .open_host_job(
                NewHostJob {
                    job_id: job_id.to_owned(),
                    project_id: project.id.clone(),
                    agent: agent.to_owned(),
                    profile: "host".to_owned(),
                    prompt: prompt.to_owned(),
                    plan_json: dumps_unicode(&plan),
                    session: slug.to_owned(),
                    board_id,
                    phase: host.phase,
                    role: role.to_owned(),
                },
                model,
            )
            .await
            .map_err(api_error)
    }

    /// The board named by the session slug. `invalid_request` without that board or phase.
    async fn board_phase(
        &self,
        project_id: &str,
        slug: &str,
        phase: i64,
    ) -> Result<BoardView, ApiError> {
        let Some(board) = self
            .database
            .board(project_id, slug)
            .await
            .map_err(api_error)?
        else {
            return Err(invalid_request(
                format!("No board named {} exists in this project.", repr_str(slug)),
                "Create the board with board_write op=create, then pass its slug as session.",
            ));
        };
        if !board.phases.iter().any(|item| item.number == phase) {
            return Err(invalid_request(
                format!("Phase {phase} does not exist on board {}.", repr_str(slug)),
                "Pass a phase number from board_read.",
            ));
        };
        Ok(board)
    }

    /// Write a queued copy of a terminal job. Only `target`, `fresh`, and `reasoning` may differ from the source.
    pub async fn prepare_from_job(
        &self,
        new_id: &str,
        job_id: &str,
        project_id: &str,
        target: &str,
        fresh: Option<bool>,
        reasoning: Option<&str>,
    ) -> Result<(), ApiError> {
        let unknown = || {
            ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE)
                .with_next_action(LIST_JOB_ID_ACTION)
        };
        let job = self.database.job(job_id).await.map_err(api_error)?;
        let Some(job) = job.filter(|job| project_id.is_empty() || job.project_id == project_id)
        else {
            return Err(unknown());
        };
        let record = self
            .database
            .job_record(job_id)
            .await
            .map_err(api_error)?
            .unwrap_or_default();
        if record.get("owner").and_then(Value::as_str) == Some("host") {
            return Err(
                ApiError::new(ErrorCode::InvalidRequest, "A host job cannot be copied.")
                    .with_next_action(
                        "Start a new agent in the host, or submit a new job with agent and prompt.",
                    ),
            );
        }
        if !COPYABLE_STATES.contains(&job.state.as_str()) {
            return Err(ApiError::new(
                ErrorCode::InvalidState,
                format!("Job cannot be copied from state {}.", job.state),
            )
            .with_next_action("Call wait or submit a new job."));
        }
        if record
            .get("content_pruned")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            != 0
        {
            return Err(ApiError::new(
                ErrorCode::InvalidState,
                "The job's prompt was pruned and cannot be copied.",
            )
            .with_next_action("Call submit with a new prompt."));
        }
        let plan_json = record
            .get("plan_json")
            .and_then(Value::as_str)
            .unwrap_or("");
        let review_of = stored_review_of(plan_json, job_id)?;
        let resolved_reasoning = match reasoning {
            None => stored_reasoning(plan_json, job_id)?,
            Some(value) => value.to_owned(),
        };
        let stored_fresh = record.get("fresh").and_then(Value::as_i64).unwrap_or(0) != 0;
        let request = SubmitRequest {
            project_id: job.project_id.clone(),
            agent: job.agent.clone(),
            prompt: record
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            session: job.session.clone(),
            profile: job.profile.clone(),
            fresh: fresh.unwrap_or(stored_fresh),
            from_job: job_id.to_owned(),
            target: py_strip(target).to_owned(),
            after: job.target_id.clone(),
            next_target: job.result.next_target.clone().unwrap_or_default(),
            review_of,
            reasoning: resolved_reasoning,
            phase: job.phase,
            session_key: record
                .get("session_key")
                .and_then(Value::as_str)
                .map(str::to_owned),
            job_id: new_id.to_owned(),
            copy_fresh: None,
            copy_reasoning: None,
        };
        self.prepare(&request).await.map(|_| ())
    }

    async fn attempted_identities(
        &self,
        review_of: &[String],
    ) -> Result<std::collections::BTreeSet<(String, String)>, ApiError> {
        let mut identities = std::collections::BTreeSet::new();
        for source_id in review_of {
            let Some(record) = self
                .database
                .job_record(source_id)
                .await
                .map_err(api_error)?
            else {
                return Err(ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE)
                    .with_next_action(LIST_JOB_ID_ACTION));
            };
            let state = record.get("state").and_then(Value::as_str).unwrap_or("");
            if !TERMINAL_STATES
                .iter()
                .any(|terminal| terminal.as_str() == state)
            {
                return Err(ApiError::new(
                    ErrorCode::InvalidState,
                    format!("Job {source_id} in review_of is in non-terminal state {state}."),
                )
                .with_next_action(
                    "Wait for the listed job to finish before submitting the review.",
                ));
            }
            let attempts = self
                .database
                .job_attempts(source_id)
                .await
                .map_err(api_error)?;
            if attempts.is_empty() {
                continue;
            }
            let snapshots = plan_target_identities(
                record
                    .get("plan_json")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                source_id,
            )?;
            for attempt in attempts {
                let attempt_target = attempt.get("target").and_then(Value::as_str).unwrap_or("");
                let Some(identity) = snapshots.get(attempt_target) else {
                    return Err(ApiError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "Attempt target {} of job {source_id} in review_of is missing from its plan.",
                            repr_str(attempt_target)
                        ),
                    )
                    .with_next_action("Inspect the listed job's stored plan before retrying."));
                };
                identities.insert(identity.clone());
            }
        }
        Ok(identities)
    }

    async fn exclude_review_targets(
        &self,
        mut plan: ExecutionPlan,
        review_of: &[String],
    ) -> Result<ExecutionPlan, AdmitError> {
        let excluded_identities = self.attempted_identities(review_of).await?;
        let is_excluded = |target: &crate::config::TargetConfig| {
            excluded_identities.contains(&review_identity(&target.backend, &target.model))
        };
        let excluded_ids: Vec<String> = plan
            .targets
            .iter()
            .filter(|target| is_excluded(target))
            .map(|target| target.id.clone())
            .collect();
        let remaining: Vec<_> = plan
            .targets
            .iter()
            .filter(|target| !is_excluded(target))
            .cloned()
            .collect();
        if remaining.is_empty() {
            return Err(PlanError::Unrouted(format!(
                "No independent target remains for agent {} in profile {} after review_of excluded: {}.",
                repr_str(&plan.agent),
                repr_str(&plan.profile),
                excluded_ids.join(", ")
            ))
            .into());
        }
        let remaining_ids: Vec<String> = remaining.iter().map(|target| target.id.clone()).collect();
        plan.selection.targets = remaining_ids.clone();
        plan.environment_targets
            .retain(|value| remaining_ids.contains(value));
        plan.targets = remaining;
        plan.review_of = review_of.to_vec();
        plan.excluded_targets = excluded_ids;
        Ok(plan)
    }

    async fn pin_target(
        &self,
        mut plan: ExecutionPlan,
        selected_profile: &str,
        target: &str,
        after: &str,
        next_target: &str,
    ) -> Result<ExecutionPlan, AdmitError> {
        let ids: Vec<String> = plan
            .targets
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect();
        let names = ids.join(", ");
        let mut target_id = if !target.is_empty() {
            target.to_owned()
        } else if ids.iter().any(|id| id == next_target) {
            next_target.to_owned()
        } else {
            String::new()
        };
        if target_id.is_empty() {
            let start = ids
                .iter()
                .position(|id| id == after)
                .map_or(0, |index| index + 1);
            if start >= plan.targets.len() {
                return Err(ApiError::new(
                    ErrorCode::TargetsUnavailable,
                    "No target follows the job's target in profile order.",
                )
                .with_next_action(format!(
                    "Call submit with from_job and target set to one of: {names}."
                ))
                .into());
            }
            let mut following = plan.clone();
            following.targets = plan.targets[start..].to_vec();
            self.ensure_candidates_available(&following).await?;
            target_id = self
                .following_target(&plan, after)
                .await?
                .unwrap_or_default();
        }
        let Some(pinned) = plan
            .targets
            .iter()
            .find(|candidate| candidate.id == target_id)
            .cloned()
        else {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "Target {} is not in profile {selected_profile}; profile targets: {names}.",
                    repr_str(&target_id)
                ),
            )
            .with_next_action(format!(
                "Call submit with from_job and target set to one of: {names}."
            ))
            .into());
        };
        plan.selection.targets = vec![pinned.id.clone()];
        plan.environment_targets.retain(|value| *value == pinned.id);
        plan.targets = vec![pinned];
        Ok(plan)
    }

    /// The next target after `after` in profile order whose circuit is closed.
    pub async fn following_target(
        &self,
        plan: &ExecutionPlan,
        after: &str,
    ) -> Result<Option<String>, ApiError> {
        let start = plan
            .targets
            .iter()
            .position(|target| target.id == after)
            .map_or(0, |index| index + 1);
        let now = now_micros();
        for target in &plan.targets[start..] {
            let health = self
                .database
                .target_health(&target_execution_key(target))
                .await
                .map_err(api_error)?;
            if !TargetPool::is_circuit_open(&health.circuit_open_until, now, &health.probe_job_id) {
                return Ok(Some(target.id.clone()));
            }
        }
        Ok(None)
    }

    /// Fail with `targets_unavailable` when the circuit of every candidate target is open.
    pub async fn ensure_candidates_available(&self, plan: &ExecutionPlan) -> Result<(), ApiError> {
        let now = now_micros();
        let mut opened = Vec::new();
        for target in &plan.targets {
            let health = self
                .database
                .target_health(&target_execution_key(target))
                .await
                .map_err(api_error)?;
            if TargetPool::is_circuit_open(&health.circuit_open_until, now, &health.probe_job_id) {
                opened.push(health);
            }
        }
        if opened.len() != plan.targets.len() {
            return Ok(());
        }
        let cooldown = self.lock_catalogs().current.breaker_base_cooldown_s;
        let delays: Vec<u64> = opened
            .iter()
            .map(|health| {
                let until = health.circuit_open_until.as_str();
                match parse_iso_micros(until) {
                    _ if until.is_empty() => cooldown,
                    Some(until_micros) if until_micros > now => {
                        let seconds = (until_micros - now + 999_999) / 1_000_000;
                        seconds.max(1) as u64
                    }
                    Some(_) => cooldown,
                    None => cooldown,
                }
            })
            .collect();
        Err(ApiError::new(
            ErrorCode::TargetsUnavailable,
            "All candidate targets are temporarily unavailable.",
        )
        .with_next_action("Wait for a target to recover, then retry.")
        .with_retry_after(delays.into_iter().min().unwrap_or(cooldown)))
    }
}

/// Submit a job: write its queued row and return the row. The scheduler picks it up afterwards.
pub async fn submit(
    ctx: &RunnerContext,
    mut request: SubmitRequest,
) -> Result<JobRecord, ApiError> {
    if request.job_id.is_empty() {
        request.job_id = uuid::Uuid::new_v4().to_string();
    }
    if request.from_job.is_empty() {
        ctx.admission.prepare(&request).await?;
    } else {
        ctx.admission
            .prepare_from_job(
                &request.job_id,
                &request.from_job,
                &request.project_id,
                &request.target,
                request.copy_fresh,
                request.copy_reasoning.as_deref(),
            )
            .await?;
    }
    ctx.database
        .job_record(&request.job_id)
        .await
        .map_err(api_error)?
        .ok_or_else(|| ApiError::internal("The job row is missing after admission."))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::inspection::{LocSeg, Scope, make_issue};
    use crate::config::{TargetConfig, TargetSelection};
    use crate::models::JobState;
    use crate::runner::agy_catalog::{
        CatalogRunner, DEFAULT_CACHE_LOCK, load_catalog, reset_cache,
    };
    use crate::runner::attempts::harness::*;
    use crate::runner::drivers::{DriverOutcome, DriverResult};
    use crate::runner::session_scope::job_session_key;
    use crate::runner::{RunnerOptions, run_job};
    use crate::store::attempts::AttemptOutcome;
    use crate::store::health::FailureOptions;
    use crate::store::jobs::FinishJob;
    use refract_agent_cli::transport::CancelToken;

    const PHASES_JSON: &str = r#"[
        {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
        {"number": 2, "title": "Two", "files": ["two"], "depends_on": []}
    ]"#;
    const RESERVED_ACTION: &str =
        "Pass a session name that does not contain ':phase:', then call submit again.";

    fn phases() -> Vec<Value> {
        serde_json::from_str(PHASES_JSON).unwrap()
    }

    fn new_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn request_for(fixture: &Fixture, agent: &str) -> SubmitRequest {
        SubmitRequest {
            job_id: new_id(),
            ..SubmitRequest::new(fixture.project.id.clone(), agent, "Do the task.")
        }
    }

    async fn error_of(fixture: &Fixture, request: SubmitRequest) -> ApiError {
        fixture
            .ctx
            .admission
            .prepare(&request)
            .await
            .expect_err("the admission must fail")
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

    fn strings(value: &Value) -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect()
    }

    fn target_ids(plan: &Value) -> Vec<String> {
        plan["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn model_target(id: &str, backend: &str, model: &str, reasoning: &str) -> TargetConfig {
        let mut target = TargetConfig::new(id, backend);
        target.model = model.to_owned();
        target.reasoning = reasoning.to_owned();
        target
    }

    async fn fixture_of(targets: Vec<TargetConfig>) -> Fixture {
        Fixture::new(ScriptedDrivers::of(vec![]), targets).await
    }

    /// Admit a job and record attempts as (target ID, state, attempt model column).
    async fn finish_job_with_attempts(
        fixture: &Fixture,
        project_id: &str,
        attempts: &[(&str, &str, &str)],
        final_state: &str,
    ) -> String {
        let database = fixture.database();
        let job_id = new_id();
        fixture
            .ctx
            .admission
            .prepare(&SubmitRequest {
                job_id: job_id.clone(),
                ..SubmitRequest::new(project_id, "worker", "Do the task.")
            })
            .await
            .unwrap();
        if attempts.is_empty() {
            database
                .finish_job(&job_id, final_state, FinishJob::default())
                .await
                .unwrap();
            return job_id;
        }
        assert!(database.start_job(&job_id).await.unwrap());
        for (index, (target_id, state, model)) in attempts.iter().enumerate() {
            let reason = if index == 0 { "initial" } else { "fallback" };
            let attempt_id = database
                .begin_attempt(&job_id, target_id, reason, "", None, "")
                .await
                .unwrap()
                .expect("an open attempt");
            if index < attempts.len() - 1 {
                database
                    .finish_attempt(
                        attempt_id,
                        state,
                        AttemptOutcome {
                            failure_kind: (*state == "failed").then(|| "transient".to_owned()),
                            replay_safe: true,
                            model: (*model).to_owned(),
                            ..AttemptOutcome::default()
                        },
                    )
                    .await
                    .unwrap();
            } else {
                database
                    .finish_job(
                        &job_id,
                        final_state,
                        FinishJob {
                            target: (*target_id).to_owned(),
                            model: (*model).to_owned(),
                            ..FinishJob::default()
                        },
                    )
                    .await
                    .unwrap();
            }
        }
        job_id
    }

    async fn review(fixture: &Fixture, review_of: &[&str]) -> Result<String, ApiError> {
        let request = SubmitRequest {
            job_id: new_id(),
            review_of: review_of.iter().map(|id| (*id).to_owned()).collect(),
            ..SubmitRequest::new(fixture.project.id.clone(), "review", "Review changes.")
        };
        fixture
            .ctx
            .admission
            .prepare(&request)
            .await
            .map(|_| request.job_id)
    }

    // Agent names.

    #[tokio::test]
    async fn submit_accepts_an_agent_that_the_profile_maps() {
        let fixture = fixture_of(vec![target("a")]).await;

        let (_, agent, profile) = fixture
            .ctx
            .admission
            .prepare(&request_for(&fixture, "review"))
            .await
            .unwrap();

        assert_eq!((agent.as_str(), profile.as_str()), ("review", "balanced"));
    }

    #[tokio::test]
    async fn building_the_runner_creates_no_agent_or_rule_directory() {
        let fixture = fixture_of(vec![target("a")]).await;

        assert!(!fixture.config.home.join("agents").exists());
        assert!(!fixture.config.home.join("rules").exists());
    }

    #[tokio::test]
    async fn an_unrouted_agent_has_its_code_and_next_action() {
        let fixture = fixture_of(vec![target("a")]).await;

        let error = error_of(&fixture, request_for(&fixture, "custom")).await;

        assert_eq!(error.code, ErrorCode::AgentUnrouted);
        assert!(error.message.contains("does not map agent 'custom'"));
        assert_eq!(
            error.next_action,
            "Choose another profile, or add the agent to the profile."
        );
    }

    #[tokio::test]
    async fn a_profile_issue_is_config_invalid_with_its_loc() {
        let fixture = Fixture::build(
            ScriptedDrivers::of(vec![]),
            |home| {
                let mut config = config_for(home, vec![target("a")]);
                let loc = vec![
                    LocSeg::from("profiles"),
                    LocSeg::from("balanced"),
                    LocSeg::from("advise"),
                    LocSeg::from("targets"),
                    LocSeg::from(0usize),
                ];
                config.profile_issues.insert(
                    ("balanced".to_owned(), Some("advise".to_owned())),
                    make_issue("unknown_target", loc, Scope::Global, None),
                );
                config
            },
            RunnerOptions::default(),
        )
        .await;

        let error = error_of(&fixture, request_for(&fixture, "advise")).await;

        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert!(
            error
                .message
                .contains("loc=profiles.balanced.advise.targets.0")
        );
        assert_eq!(error.next_action, "Fix the config entry named in loc.");
        fixture
            .ctx
            .admission
            .prepare(&request_for(&fixture, "review"))
            .await
            .unwrap();
    }

    // Review_of.

    #[tokio::test]
    async fn review_of_excludes_matching_backend_and_model_across_reasoning_and_keeps_others() {
        let mut high = model_target("rev-codex-high", "codex", "gpt-5", "high");
        high.env.insert("A".to_owned(), "1".to_owned());
        let mut claude = model_target("rev-claude", "claude", "opus", "");
        claude.env.insert("B".to_owned(), "2".to_owned());
        let fixture = fixture_of(vec![
            model_target("worker-codex-low", "codex", "gpt-5", "low"),
            high,
            model_target("rev-codex-empty", "codex", "", ""),
            model_target("rev-pi-same-model", "pi", "gpt-5", ""),
            claude,
        ])
        .await;
        let project = fixture.project.id.clone();
        let implemented = finish_job_with_attempts(
            &fixture,
            &project,
            &[("worker-codex-low", "succeeded", "")],
            "succeeded",
        )
        .await;

        let review_id = review(&fixture, &[&implemented]).await.unwrap();

        let plan = plan_of(&fixture, &review_id).await;
        let kept = ["rev-codex-empty", "rev-pi-same-model", "rev-claude"];
        assert_eq!(strings(&plan["selection"]["targets"]), kept);
        assert_eq!(target_ids(&plan), kept);
        assert_eq!(strings(&plan["environment_targets"]), ["rev-claude"]);
        assert_eq!(strings(&plan["review_of"]), [implemented.as_str()]);
        assert_eq!(
            strings(&plan["excluded_targets"]),
            ["worker-codex-low", "rev-codex-high"]
        );
    }

    #[tokio::test]
    async fn review_of_empty_model_matches_only_an_empty_model_on_the_same_backend_using_the_plan_snapshot()
     {
        let fixture = fixture_of(vec![
            model_target("codex-default-1", "codex", "", ""),
            model_target("codex-default-2", "codex", "", "high"),
            model_target("codex-explicit", "codex", "gpt-5", ""),
            model_target("claude-default", "claude", "", ""),
        ])
        .await;
        let project = fixture.project.id.clone();
        // The attempt row records the model "gpt-5" that the worker reported, but the plan snapshot has "".
        let implemented = finish_job_with_attempts(
            &fixture,
            &project,
            &[("codex-default-1", "succeeded", "gpt-5")],
            "succeeded",
        )
        .await;

        let review_id = review(&fixture, &[&implemented]).await.unwrap();

        let plan = plan_of(&fixture, &review_id).await;
        assert_eq!(
            strings(&plan["selection"]["targets"]),
            ["codex-explicit", "claude-default"]
        );
        assert_eq!(
            strings(&plan["excluded_targets"]),
            ["codex-default-1", "codex-default-2"]
        );
    }

    #[tokio::test]
    async fn review_of_counts_failed_attempts_and_combines_several_listed_jobs() {
        let fixture = fixture_of(vec![
            model_target("t1", "codex", "m1", ""),
            model_target("t2", "claude", "m2", ""),
            model_target("t3", "pi", "m3", ""),
            model_target("t4", "agy", "m4", ""),
        ])
        .await;
        let project = fixture.project.id.clone();
        let implemented = finish_job_with_attempts(
            &fixture,
            &project,
            &[("t1", "failed", ""), ("t2", "succeeded", "")],
            "succeeded",
        )
        .await;
        let fix =
            finish_job_with_attempts(&fixture, &project, &[("t3", "succeeded", "")], "succeeded")
                .await;

        let review_id = review(&fixture, &[&implemented, &fix]).await.unwrap();

        let plan = plan_of(&fixture, &review_id).await;
        assert_eq!(strings(&plan["selection"]["targets"]), ["t4"]);
        assert_eq!(
            strings(&plan["review_of"]),
            [implemented.as_str(), fix.as_str()]
        );
        assert_eq!(strings(&plan["excluded_targets"]), ["t1", "t2", "t3"]);
    }

    #[tokio::test]
    async fn review_of_with_every_target_excluded_is_agent_unrouted() {
        let fixture = fixture_of(vec![
            model_target("t1", "codex", "m1", "low"),
            model_target("t2", "codex", "m1", "high"),
        ])
        .await;
        let project = fixture.project.id.clone();
        let implemented =
            finish_job_with_attempts(&fixture, &project, &[("t1", "succeeded", "")], "succeeded")
                .await;

        let error = review(&fixture, &[&implemented]).await.unwrap_err();

        assert_eq!(error.code, ErrorCode::AgentUnrouted);
        assert!(error.message.contains("review_of"));
        assert!(error.message.contains("t1") && error.message.contains("t2"));
        assert_eq!(fixture.database().jobs(&project).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn review_of_with_the_remaining_circuits_open_is_targets_unavailable() {
        let targets = vec![
            model_target("t1", "codex", "m1", ""),
            model_target("t2", "claude", "m2", ""),
        ];
        let fixture = fixture_of(targets.clone()).await;
        let project = fixture.project.id.clone();
        let implemented =
            finish_job_with_attempts(&fixture, &project, &[("t1", "succeeded", "")], "succeeded")
                .await;
        fixture
            .database()
            .record_target_failure(
                &target_execution_key(&targets[1]),
                "",
                FailureOptions {
                    immediate: true,
                    base_cooldown_s: 9,
                    ..FailureOptions::default()
                },
            )
            .await
            .unwrap();

        let error = review(&fixture, &[&implemented]).await.unwrap_err();

        assert_eq!(error.code, ErrorCode::TargetsUnavailable);
        assert!(error.retry_after_s.is_some_and(|seconds| seconds >= 1));
    }

    fn two_targets() -> Vec<TargetConfig> {
        vec![
            model_target("t1", "codex", "m1", ""),
            model_target("t2", "claude", "m2", ""),
        ]
    }

    #[tokio::test]
    async fn review_of_an_unknown_job_is_unknown_job() {
        let fixture = fixture_of(two_targets()).await;

        let error = review(&fixture, &["does-not-exist"]).await.unwrap_err();

        assert_eq!(error.code, ErrorCode::UnknownJob);
    }

    #[tokio::test]
    async fn review_of_accepts_a_terminal_job_from_another_project() {
        let fixture = fixture_of(vec![
            model_target("t1", "codex", "m1", "low"),
            model_target("t1-high", "codex", "m1", "high"),
            model_target("t2", "claude", "m2", ""),
        ])
        .await;
        let other_root = fixture.dir.path().join("other-project");
        std::fs::create_dir_all(&other_root).unwrap();
        let other = crate::runner::projects::resolve_project(
            fixture.database(),
            &fixture.config,
            &other_root.to_string_lossy(),
        )
        .await
        .unwrap();
        let other_job =
            finish_job_with_attempts(&fixture, &other.id, &[("t1", "succeeded", "")], "succeeded")
                .await;

        let review_id = review(&fixture, &[&other_job]).await.unwrap();

        let plan = plan_of(&fixture, &review_id).await;
        assert_eq!(strings(&plan["selection"]["targets"]), ["t2"]);
        assert_eq!(target_ids(&plan), ["t2"]);
        assert_eq!(strings(&plan["review_of"]), [other_job.as_str()]);
        assert_eq!(strings(&plan["excluded_targets"]), ["t1", "t1-high"]);
    }

    #[tokio::test]
    async fn review_of_a_job_that_is_not_terminal_is_invalid_state() {
        for state in ["queued", "running"] {
            let fixture = fixture_of(two_targets()).await;
            let active = request_for(&fixture, "worker");
            fixture.ctx.admission.prepare(&active).await.unwrap();
            if state == "running" {
                assert!(fixture.database().start_job(&active.job_id).await.unwrap());
            }

            let error = review(&fixture, &[&active.job_id]).await.unwrap_err();

            assert_eq!(error.code, ErrorCode::InvalidState, "state {state}");
        }
    }

    #[tokio::test]
    async fn review_of_a_job_without_attempts_excludes_nothing() {
        let fixture = fixture_of(two_targets()).await;
        let project = fixture.project.id.clone();
        let cancelled = finish_job_with_attempts(&fixture, &project, &[], "cancelled").await;

        let review_id = review(&fixture, &[&cancelled]).await.unwrap();

        let plan = plan_of(&fixture, &review_id).await;
        assert_eq!(strings(&plan["selection"]["targets"]), ["t1", "t2"]);
        assert_eq!(strings(&plan["review_of"]), [cancelled.as_str()]);
        assert!(strings(&plan["excluded_targets"]).is_empty());
    }

    #[tokio::test]
    async fn review_of_an_attempt_target_missing_from_the_stored_plan_is_config_invalid() {
        let fixture = fixture_of(two_targets()).await;
        let project = fixture.project.id.clone();
        let corrupt =
            finish_job_with_attempts(&fixture, &project, &[("t1", "succeeded", "")], "succeeded")
                .await;
        let mut stored = plan_of(&fixture, &corrupt).await;
        let kept: Vec<Value> = stored["targets"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["id"] != "t1")
            .cloned()
            .collect();
        stored["targets"] = Value::Array(kept);
        let (text, id) = (stored.to_string(), corrupt.clone());
        fixture
            .database()
            .write(move |tx| tx.execute("UPDATE jobs SET plan_json=? WHERE id=?", [text, id]))
            .await
            .unwrap();

        let error = review(&fixture, &[&corrupt]).await.unwrap_err();

        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }

    #[tokio::test]
    async fn review_of_ids_are_validated_before_planning() {
        let fixture = fixture_of(two_targets()).await;

        let twice = review(&fixture, &["a", "a"]).await.unwrap_err();
        let blank = review(&fixture, &[" "]).await.unwrap_err();
        let many: Vec<String> = (0..17).map(|n| format!("job-{n}")).collect();
        let many_refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let too_many = review(&fixture, &many_refs).await.unwrap_err();

        for error in [twice, blank, too_many] {
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
    }

    fn assert_reserved(error: &ApiError, session: &str) {
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.next_action, RESERVED_ACTION);
        assert_eq!(
            error.message,
            format!(
                "Session '{session}' contains ':phase:', which Refract reserves for board phase jobs."
            )
        );
    }

    async fn job_count(fixture: &Fixture) -> usize {
        fixture
            .database()
            .jobs(&fixture.project.id)
            .await
            .unwrap()
            .len()
    }

    #[tokio::test]
    async fn an_unphased_submit_rejects_a_session_that_names_a_phase_session_key() {
        let fixture = fixture_of(vec![target("a")]).await;
        fixture
            .database()
            .create_board(&fixture.project.id, "plan", phases())
            .await
            .unwrap();

        let error = submit(
            &fixture.ctx,
            SubmitRequest {
                session: "plan:phase:1".to_owned(),
                ..fixture.request()
            },
        )
        .await
        .unwrap_err();

        assert_reserved(&error, "plan:phase:1");
        assert_eq!(job_count(&fixture).await, 0);
    }

    #[tokio::test]
    async fn a_phase_submit_rejects_a_session_that_names_a_phase_session_key() {
        let fixture = fixture_of(vec![target("a")]).await;
        fixture
            .database()
            .create_board(&fixture.project.id, "plan", phases())
            .await
            .unwrap();

        let error = submit(
            &fixture.ctx,
            SubmitRequest {
                session: "plan:phase:1".to_owned(),
                phase: Some(1),
                ..fixture.request()
            },
        )
        .await
        .unwrap_err();

        assert_reserved(&error, "plan:phase:1");
        assert_eq!(job_count(&fixture).await, 0);
    }

    #[tokio::test]
    async fn from_job_rejects_a_stored_session_that_names_a_phase_session_key() {
        let fixture = fixture_of(vec![target("a")]).await;
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();
        fixture
            .database()
            .create_job(NewJob {
                job_id: "j-source".to_owned(),
                project_id: fixture.project.id.clone(),
                agent: "worker".to_owned(),
                profile: "balanced".to_owned(),
                prompt: "work".to_owned(),
                plan_json: dumps_unicode(&execution_plan_data(&plan)),
                session: "plan:phase:1".to_owned(),
                ..NewJob::default()
            })
            .await
            .unwrap();
        fixture
            .database()
            .write(|tx| tx.execute("UPDATE jobs SET state='failed' WHERE id='j-source'", []))
            .await
            .unwrap();

        let error = submit(
            &fixture.ctx,
            SubmitRequest {
                project_id: fixture.project.id.clone(),
                from_job: "j-source".to_owned(),
                ..SubmitRequest::default()
            },
        )
        .await
        .unwrap_err();

        assert_reserved(&error, "plan:phase:1");
        assert_eq!(job_count(&fixture).await, 1);
    }

    #[tokio::test]
    async fn submit_accepts_a_session_without_the_phase_marker() {
        for session in [
            "plan",
            "plan:phase",
            "phase:1",
            "plan-phase-1",
            "plan:phases:1",
        ] {
            let fixture = fixture_of(vec![target("a")]).await;

            let ran = fixture.run(fixture.session_request(session)).await;

            assert_eq!(ran.state(), "succeeded", "session {session}");
            let record = fixture
                .database()
                .job_record(&ran.job_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record["session"], session);
        }
    }

    #[tokio::test]
    async fn a_board_phase_submit_still_uses_the_board_slug_as_session() {
        let fixture = fixture_of(vec![target("a")]).await;
        fixture
            .database()
            .create_board(&fixture.project.id, "plan", phases())
            .await
            .unwrap();

        let ran = fixture
            .run(SubmitRequest {
                phase: Some(1),
                ..fixture.session_request("plan")
            })
            .await;

        assert_eq!(ran.state(), "succeeded");
        let record = fixture
            .database()
            .job_record(&ran.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record["session"], "plan");
    }

    fn primary(backend: &str) -> TargetConfig {
        let mut primary = target_with("primary", backend);
        primary.max_concurrency = 4;
        primary
    }

    async fn create_board(
        fixture: &Fixture,
        state: Option<Value>,
    ) -> crate::store::board_views::BoardView {
        let database = fixture.database();
        let board = database
            .create_board(&fixture.project.id, "plan", phases())
            .await
            .unwrap();
        match state {
            None => board,
            Some(state) => database
                .write_board_state(&board.id, board.revision, None, Some(state))
                .await
                .unwrap(),
        }
    }

    fn phase_request(fixture: &Fixture, prompt: &str, phase: Option<i64>) -> SubmitRequest {
        SubmitRequest {
            prompt: prompt.to_owned(),
            phase,
            ..fixture.session_request("plan")
        }
    }

    async fn create_queued_job(
        fixture: &Fixture,
        job_id: &str,
        board_id: Option<&str>,
        phase: Option<i64>,
        session_key: Option<&str>,
    ) {
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();
        fixture
            .database()
            .create_job(NewJob {
                job_id: job_id.to_owned(),
                project_id: fixture.project.id.clone(),
                agent: "worker".to_owned(),
                profile: "balanced".to_owned(),
                prompt: format!("run {job_id}"),
                plan_json: dumps_unicode(&execution_plan_data(&plan)),
                session: "plan".to_owned(),
                board_id: board_id.map(str::to_owned),
                phase,
                session_key: session_key.map(str::to_owned),
                ..NewJob::default()
            })
            .await
            .unwrap();
    }

    async fn record_of(fixture: &Fixture, job_id: &str) -> Row {
        fixture
            .database()
            .job_record(job_id)
            .await
            .unwrap()
            .unwrap()
    }

    /// A step whose result names the session "sid-" plus the prompt when the call has no session to resume.
    fn named_session_step() -> Step {
        let respond: Respond = Arc::new(|request| {
            let session = if request.session_id.is_empty() {
                format!("sid-{}", request.prompt)
            } else {
                request.session_id.clone()
            };
            DriverResult::new(DriverOutcome::Success, session, "done", "", "")
        });
        Step {
            respond: Some(respond),
            ..Step::new(ok())
        }
    }

    fn call_sessions(drivers: &ScriptedDrivers) -> BTreeMap<String, String> {
        drivers
            .prompts()
            .into_iter()
            .zip(drivers.calls())
            .map(|(prompt, (_, session))| (prompt, session))
            .collect()
    }

    fn round_robin(targets: Vec<TargetConfig>) -> impl FnOnce(&std::path::Path) -> Config {
        move |home| {
            let mut config = config_for(home, targets.clone());
            let selection = TargetSelection {
                strategy: "round-robin".to_owned(),
                ..TargetSelection::new(targets.iter().map(|t| t.id.clone()).collect())
            };
            set_selection(&mut config, selection);
            config
        }
    }

    async fn fixture_with(drivers: Arc<ScriptedDrivers>, targets: Vec<TargetConfig>) -> Fixture {
        Fixture::new(drivers, targets).await
    }

    #[tokio::test]
    async fn a_queued_job_runs_under_its_phase_scoped_session_key_and_keeps_the_unphased_key() {
        // The scheduler key of Python is job_session_key of the stored row. The scheduler belongs to Phase 12.
        let fixture = fixture_of(vec![primary("codex")]).await;
        let board = create_board(&fixture, None).await;
        create_queued_job(&fixture, "j-p1", Some(&board.id), Some(1), None).await;
        create_queued_job(&fixture, "j-p2", Some(&board.id), Some(2), None).await;
        create_queued_job(&fixture, "j-plain", None, None, None).await;

        let mut keys = Vec::new();
        for id in ["j-p1", "j-p2", "j-plain"] {
            keys.push(job_session_key(&record_of(&fixture, id).await));
        }

        assert_eq!(keys, ["plan:phase:1", "plan:phase:2", "plan"]);
        for id in ["j-p1", "j-p2", "j-plain"] {
            assert_eq!(record_of(&fixture, id).await["session"], "plan");
        }
    }

    #[tokio::test]
    async fn a_queued_job_uses_its_stored_session_key() {
        let fixture = fixture_of(vec![primary("codex")]).await;
        let board = create_board(&fixture, None).await;
        create_queued_job(
            &fixture,
            "j-p1",
            Some(&board.id),
            Some(1),
            Some("plan:phase:*"),
        )
        .await;
        create_queued_job(
            &fixture,
            "j-p2",
            Some(&board.id),
            Some(2),
            Some("plan:phase:*"),
        )
        .await;

        for id in ["j-p1", "j-p2"] {
            assert_eq!(
                job_session_key(&record_of(&fixture, id).await),
                "plan:phase:*"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_job_runner_holds_a_phase_scoped_session_lock() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let drivers = ScriptedDrivers::new((0..3).map(|_| Step::gated(ok(), &gate)).collect());
        let fixture = Arc::new(fixture_with(drivers.clone(), vec![primary("codex")]).await);
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let cancel = CancelToken::new();
        let mut jobs = Vec::new();
        for (prompt, phase) in [("one", Some(1)), ("two", Some(2)), ("plain", None)] {
            let job_id = fixture
                .submit_job(phase_request(&fixture, prompt, phase))
                .await;
            jobs.push((job_id.clone(), fixture.spawn_job(&job_id, &cancel)));
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                drivers.started.notified(),
            )
            .await
            .expect("the job never reached the driver");
        }

        let mut keys = fixture.ctx.executor.pool.session_lock_keys();
        keys.sort();

        let project = fixture.project.id.clone();
        let mut expected: Vec<(String, String, String)> = ["plan", "plan:phase:1", "plan:phase:2"]
            .iter()
            .map(|session| (project.clone(), (*session).to_owned(), "worker".to_owned()))
            .collect();
        expected.sort();
        assert_eq!(keys, expected);
        gate.close();
        for (job_id, handle) in jobs {
            handle.await.unwrap();
            assert_eq!(
                fixture
                    .database()
                    .job(&job_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                JobState::Succeeded
            );
        }
    }

    #[tokio::test]
    async fn a_resumed_phase_job_reuses_its_own_worker_session_and_ignores_other_phases() {
        let steps = (0..6).map(|_| named_session_step()).collect();
        let drivers = ScriptedDrivers::new(steps);
        let fixture = fixture_with(drivers.clone(), vec![primary("codex")]).await;
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let key = target_execution_key(&fixture.config.targets[0]);
        let project = fixture.project.id.clone();

        for (prompt, phase) in [
            ("p1-init", Some(1)),
            ("p2-init", Some(2)),
            ("plain-init", None),
        ] {
            let ran = fixture.run(phase_request(&fixture, prompt, phase)).await;
            assert_eq!(ran.state(), "succeeded");
        }

        let database = fixture.database();
        assert_eq!(
            database
                .session(&project, "plan:phase:1", "worker", &key)
                .await
                .unwrap(),
            "sid-p1-init"
        );
        assert_eq!(
            database
                .session(&project, "plan:phase:2", "worker", &key)
                .await
                .unwrap(),
            "sid-p2-init"
        );
        assert_eq!(
            database
                .session(&project, "plan", "worker", &key)
                .await
                .unwrap(),
            "sid-plain-init"
        );
        for (prompt, phase) in [
            ("p1-resume", Some(1)),
            ("p2-resume", Some(2)),
            ("plain-resume", None),
        ] {
            let ran = fixture.run(phase_request(&fixture, prompt, phase)).await;
            assert_eq!(ran.state(), "succeeded");
        }
        let seen = call_sessions(&drivers);
        assert_eq!(seen["p1-resume"], "sid-p1-init");
        assert_eq!(seen["p2-resume"], "sid-p2-init");
        assert_eq!(seen["plain-resume"], "sid-plain-init");
    }

    #[tokio::test]
    async fn the_phase_scope_applies_before_the_env_scope_for_worker_sessions() {
        use sha2::{Digest, Sha256};
        let mut env_target = primary("codex");
        env_target
            .env
            .insert("ENDPOINT".to_owned(), "example".to_owned());
        let resolver: crate::runner::attempts::EnvResolver = Arc::new(|_project, _target| {
            Ok((
                BTreeMap::from([("ENDPOINT".to_owned(), "example".to_owned())]),
                "revision-context".to_owned(),
            ))
        });
        let steps = (0..4).map(|_| named_session_step()).collect();
        let drivers = ScriptedDrivers::new(steps);
        let targets = vec![env_target.clone()];
        let fixture = Fixture::build(
            drivers.clone(),
            |home| config_for(home, targets),
            RunnerOptions {
                environment_resolver: Some(resolver),
                ..RunnerOptions::default()
            },
        )
        .await;
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let project = fixture.project.id.clone();
        let digest = Sha256::digest(format!("{project}revision-context").as_bytes());
        let revision: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let revision = &revision[..20];
        let env_key = format!("{}:env:{revision}", target_execution_key(&env_target));

        for (prompt, phase) in [
            ("p1-init", Some(1)),
            ("p2-init", Some(2)),
            ("plain-init", None),
        ] {
            let ran = fixture.run(phase_request(&fixture, prompt, phase)).await;
            assert_eq!(ran.state(), "succeeded");
        }

        let database = fixture.database();
        for (session, expected) in [
            (format!("plan:phase:1:env:{revision}"), "sid-p1-init"),
            (format!("plan:phase:2:env:{revision}"), "sid-p2-init"),
            (format!("plan:env:{revision}"), "sid-plain-init"),
        ] {
            assert_eq!(
                database
                    .session(&project, &session, "worker", &env_key)
                    .await
                    .unwrap(),
                expected
            );
        }
        let ran = fixture
            .run(phase_request(&fixture, "p1-resume", Some(1)))
            .await;
        assert_eq!(ran.state(), "succeeded");
        assert_eq!(call_sessions(&drivers)["p1-resume"], "sid-p1-init");
    }

    #[tokio::test]
    async fn phase_jobs_use_distinct_agy_session_directories() {
        let agy = primary("agy");
        let drivers = ScriptedDrivers::of(vec![]);
        let fixture = fixture_with(drivers.clone(), vec![agy.clone()]).await;
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let key = target_execution_key(&agy);
        let project = fixture.project.id.clone();

        for (prompt, phase) in [("p1", Some(1)), ("p2", Some(2)), ("plain", None)] {
            let ran = fixture.run(phase_request(&fixture, prompt, phase)).await;
            assert_eq!(ran.state(), "succeeded");
        }

        let home = &fixture.config.home;
        let expected: Vec<Option<std::path::PathBuf>> = ["plan:phase:1", "plan:phase:2", "plan"]
            .iter()
            .map(|session| {
                Some(crate::runner::instructions::agy_session_dir(
                    home, &project, session, "worker", &key,
                ))
            })
            .collect();
        let run_dirs = drivers.run_dirs.lock().unwrap().clone();
        assert_eq!(run_dirs, expected);
        let distinct: std::collections::HashSet<_> = run_dirs.into_iter().collect();
        assert_eq!(distinct.len(), 3);
    }

    #[tokio::test]
    async fn a_phase_job_reads_the_phase_scoped_sticky_target_and_ignores_the_unscoped_route() {
        let targets = vec![target_with("a", "codex"), target_with("b", "claude")];
        let drivers = ScriptedDrivers::of(vec![]);
        let fixture = Fixture::build(
            drivers.clone(),
            round_robin(targets),
            RunnerOptions::default(),
        )
        .await;
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let project = fixture.project.id.clone();
        for session in ["plan", "plan:phase:1"] {
            crate::store::sessions::set_sticky_target(
                fixture.database(),
                &project,
                session,
                "worker",
                "b",
            )
            .await
            .unwrap();
        }

        for (prompt, phase) in [("p1", Some(1)), ("p2", Some(2)), ("plain", None)] {
            let ran = fixture.run(phase_request(&fixture, prompt, phase)).await;
            assert_eq!(ran.state(), "succeeded");
        }

        let chosen: BTreeMap<String, String> = drivers
            .prompts()
            .into_iter()
            .zip(drivers.call_targets())
            .collect();
        assert_eq!(chosen["p1"], "b");
        assert_eq!(chosen["p2"], "a");
        assert_eq!(chosen["plain"], "b");
    }

    #[tokio::test]
    async fn a_succeeded_phase_job_writes_the_sticky_target_under_its_phase_scope() {
        let targets = vec![target_with("a", "codex"), target_with("b", "claude")];
        let fixture = Fixture::build(
            ScriptedDrivers::of(vec![]),
            round_robin(targets),
            RunnerOptions::default(),
        )
        .await;
        create_board(&fixture, Some(json!({"wave": [1, 2]}))).await;
        let database = fixture.database();
        let project = fixture.project.id.clone();

        let p1 = fixture.run(phase_request(&fixture, "p1", Some(1))).await;

        let p1_target = p1.job.target_id.clone();
        assert!(!p1_target.is_empty());
        assert_eq!(
            database
                .sticky_target(&project, "plan:phase:1", "worker")
                .await
                .unwrap(),
            p1_target
        );
        assert_eq!(
            database
                .sticky_target(&project, "plan", "worker")
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            database
                .sticky_target(&project, "plan:phase:2", "worker")
                .await
                .unwrap(),
            ""
        );
        let plain = fixture.run(phase_request(&fixture, "plain", None)).await;
        assert_eq!(
            database
                .sticky_target(&project, "plan", "worker")
                .await
                .unwrap(),
            plain.job.target_id
        );
        assert_eq!(
            database
                .sticky_target(&project, "plan:phase:1", "worker")
                .await
                .unwrap(),
            p1_target
        );
    }

    #[tokio::test]
    async fn sequential_phase_jobs_of_a_board_without_a_session_key_resume_one_stored_worker_session()
     {
        let drivers = ScriptedDrivers::new((0..2).map(|_| named_session_step()).collect());
        let fixture = fixture_with(drivers.clone(), vec![primary("claude")]).await;
        create_board(&fixture, None).await;
        let key = target_execution_key(&fixture.config.targets[0]);
        let project = fixture.project.id.clone();

        let p1 = fixture.run(phase_request(&fixture, "p1", Some(1))).await;
        assert_eq!(p1.state(), "succeeded");
        assert_eq!(
            fixture
                .database()
                .session(&project, "plan:phase:*", "worker", &key)
                .await
                .unwrap(),
            "sid-p1"
        );
        let p2 = fixture.run(phase_request(&fixture, "p2", Some(2))).await;
        assert_eq!(p2.state(), "succeeded");

        for ran in [&p1, &p2] {
            assert_eq!(
                record_of(&fixture, &ran.job_id).await["session_key"],
                "plan:phase:*"
            );
        }
        let seen = call_sessions(&drivers);
        assert_eq!(seen["p1"], "");
        assert_eq!(seen["p2"], "sid-p1");
        let database = fixture.database();
        assert_eq!(
            database
                .session(&project, "plan:phase:*", "worker", &key)
                .await
                .unwrap(),
            "sid-p1"
        );
        assert_eq!(
            database
                .session(&project, "plan:phase:1", "worker", &key)
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            database
                .session(&project, "plan:phase:2", "worker", &key)
                .await
                .unwrap(),
            ""
        );
    }

    #[tokio::test]
    async fn sequential_phase_jobs_of_an_auto_session_board_resume_until_a_fresh_submit() {
        // A stored `fresh` is the old name of `auto`.
        for mode in ["auto", "fresh"] {
            let drivers = ScriptedDrivers::new((0..4).map(|_| named_session_step()).collect());
            let fixture = fixture_with(drivers.clone(), vec![primary("claude")]).await;
            create_board(&fixture, Some(json!({"session": mode}))).await;

            for (prompt, phase, fresh) in [
                ("p1", 1, false),
                ("p2", 2, false),
                ("p1-fresh", 1, true),
                ("p2-after", 2, false),
            ] {
                let ran = fixture
                    .run(SubmitRequest {
                        fresh,
                        ..phase_request(&fixture, prompt, Some(phase))
                    })
                    .await;
                assert_eq!(ran.state(), "succeeded", "{mode} {prompt}");
                assert_eq!(
                    record_of(&fixture, &ran.job_id).await["session_key"],
                    "plan:phase:*",
                    "{mode} {prompt}"
                );
            }

            let seen = call_sessions(&drivers);
            assert_eq!(seen["p2"], "sid-p1", "{mode}");
            assert_eq!(seen["p1-fresh"], "", "{mode}");
            assert_eq!(seen["p2-after"], "sid-p1-fresh", "{mode}");
        }
    }

    #[tokio::test]
    async fn a_from_job_copy_keeps_the_source_session_key_after_the_board_state_changes() {
        let respond: Respond =
            Arc::new(|_| DriverResult::new(DriverOutcome::Success, "sid-shared", "done", "", ""));
        let steps = (0..3)
            .map(|_| Step {
                respond: Some(respond.clone()),
                ..Step::new(ok())
            })
            .collect();
        let drivers = ScriptedDrivers::new(steps);
        let fixture = fixture_with(drivers.clone(), vec![primary("codex")]).await;
        let board = create_board(&fixture, None).await;
        let p1 = fixture.run(phase_request(&fixture, "p1", Some(1))).await;
        assert_eq!(p1.state(), "succeeded");
        fixture
            .database()
            .write_board_state(
                &board.id,
                board.revision,
                None,
                Some(json!({"wave": [1, 2]})),
            )
            .await
            .unwrap();

        let copy = fixture
            .run(SubmitRequest {
                project_id: fixture.project.id.clone(),
                from_job: p1.job_id.clone(),
                target: "primary".to_owned(),
                ..SubmitRequest::default()
            })
            .await;
        assert_eq!(copy.state(), "succeeded");
        let later = fixture.run(phase_request(&fixture, "later", Some(1))).await;
        assert_eq!(later.state(), "succeeded");

        assert_eq!(
            record_of(&fixture, &copy.job_id).await["session_key"],
            "plan:phase:*"
        );
        assert_eq!(
            record_of(&fixture, &later.job_id).await["session_key"],
            "plan:phase:1"
        );
        let sessions: Vec<String> = drivers
            .calls()
            .into_iter()
            .map(|(_, session)| session)
            .collect();
        assert_eq!(sessions, ["", "sid-shared", ""]);
    }

    #[tokio::test]
    async fn a_from_job_copy_of_a_job_without_a_stored_key_keeps_the_null_key_and_its_phase_session()
     {
        let fixture = fixture_with(ScriptedDrivers::of(vec![]), vec![primary("codex")]).await;
        let board = create_board(&fixture, None).await;
        create_queued_job(&fixture, "j-old", Some(&board.id), Some(1), None).await;
        run_job(&fixture.ctx, "j-old").await;
        assert_eq!(
            fixture
                .database()
                .job("j-old")
                .await
                .unwrap()
                .unwrap()
                .state,
            JobState::Succeeded
        );

        let copy_id = fixture
            .submit_job(SubmitRequest {
                project_id: fixture.project.id.clone(),
                from_job: "j-old".to_owned(),
                target: "primary".to_owned(),
                ..SubmitRequest::default()
            })
            .await;

        let record = record_of(&fixture, &copy_id).await;
        assert!(record["session_key"].is_null());
        assert_eq!(job_session_key(&record), "plan:phase:1");
        run_job(&fixture.ctx, &copy_id).await;
        assert_eq!(
            fixture
                .database()
                .job(&copy_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            JobState::Succeeded
        );
    }

    #[tokio::test]
    async fn a_host_job_of_a_board_phase_stores_no_session_key() {
        let fixture = fixture_of(vec![primary("codex")]).await;
        create_board(&fixture, None).await;
        let job_id = new_id();

        fixture
            .ctx
            .admission
            .open_host(
                &job_id,
                &fixture.project.id,
                &HostOpen {
                    plan: "plan".to_owned(),
                    phase: 1,
                    role: "worker".to_owned(),
                    agent: "worker".to_owned(),
                    model: "sonnet".to_owned(),
                    prompt: "host prompt".to_owned(),
                    ..HostOpen::default()
                },
            )
            .await
            .unwrap();

        assert!(record_of(&fixture, &job_id).await["session_key"].is_null());
    }

    // Admission order, defaults, and the missing agy model.

    #[test]
    fn an_unusable_plan_names_the_project_config_file() {
        let error = plan_error(&PlanError::Invalid("malformed config".to_owned()));

        assert_eq!(error.code, ErrorCode::ConfigInvalid);
        assert_eq!(
            error.next_action,
            "Fix the project configuration in .refract/config.toml."
        );
    }

    #[tokio::test]
    async fn admission_rejects_before_planning_and_writes_no_job() {
        let fixture = fixture_of(vec![target("primary")]).await;
        let project = fixture.project.id.as_str();
        let stopping = (
            "The daemon is stopping.",
            ErrorCode::DaemonStopping,
            "Wait, then call submit again.",
        );
        let unknown = (
            "Project is not registered.",
            ErrorCode::UnknownProject,
            "Call submit with a path inside a Git repository.",
        );
        let invalid = (
            "Invalid agent name 'Invalid!'",
            ErrorCode::InvalidRequest,
            "Correct the agent or prompt and call submit again.",
        );
        for (closing, project_id, agent, (message, code, next_action)) in [
            (true, "missing", "worker", stopping),
            (false, "missing", "worker", unknown),
            (false, "missing", "no-such-workflow", unknown),
            (false, project, "Invalid!", invalid),
        ] {
            fixture
                .ctx
                .admission
                .is_closing
                .store(closing, Ordering::SeqCst);
            let request = SubmitRequest {
                job_id: "job-1".to_owned(),
                ..SubmitRequest::new(project_id, agent, "do it")
            };

            let error = fixture.ctx.admission.admit(&request).await.unwrap_err();

            assert!(error.message.contains(message), "{}", error.message);
            assert_eq!(
                (error.code, error.next_action.as_str()),
                (code, next_action)
            );
            assert!(fixture.database().job("job-1").await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn admission_fills_a_blank_profile_and_session_with_the_defaults() {
        let fixture = fixture_of(vec![target("primary")]).await;
        let request = SubmitRequest {
            job_id: "job-1".to_owned(),
            profile: "  ".to_owned(),
            ..SubmitRequest::new(fixture.project.id.clone(), "worker", "do it")
        };

        let (project, agent, profile) = fixture.ctx.admission.admit(&request).await.unwrap();

        assert_eq!(project.id, fixture.project.id);
        assert_eq!((agent.as_str(), profile.as_str()), ("worker", "balanced"));
        let job = fixture.database().job("job-1").await.unwrap().unwrap();
        assert_eq!(
            (
                job.agent.as_str(),
                job.profile.as_str(),
                job.session.as_str()
            ),
            ("worker", "balanced", "worker")
        );
    }

    const AGY_WITHOUT_NEON: &str = "other-high\tOther (High)\n";
    const AGY_WITH_NEON: &str = "neon-high\tGemini 4 Neon (High)\n";

    /// Run the body on its own runtime over a default agy cache that gives `outputs` in order. A std lock is
    /// never held across an await.
    fn with_agy_outputs<F: std::future::Future<Output = ()>>(
        outputs: &[&'static str],
        body: impl FnOnce() -> F,
    ) {
        let _guard = DEFAULT_CACHE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let queue = std::sync::Mutex::new(std::collections::VecDeque::from(outputs.to_vec()));
        let runner: CatalogRunner = Arc::new(move |_timeout| {
            Ok(queue
                .lock()
                .unwrap()
                .pop_front()
                .expect("one more catalog load than expected")
                .to_owned())
        });
        reset_cache(None, Some(runner));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(body());
        reset_cache(None, None);
    }

    async fn agy_fixture(with_codex: bool) -> Fixture {
        let mut targets = vec![model_target("agy-neon", "agy", "Gemini 4 Neon", "high")];
        if with_codex {
            targets.push(model_target("codex", "codex", "other", ""));
        }
        fixture_of(targets).await
    }

    #[test]
    fn admission_refreshes_a_stale_agy_catalog_and_drops_a_missing_target() {
        for (outputs, stale, expected) in [
            (
                &[AGY_WITHOUT_NEON, AGY_WITH_NEON][..],
                true,
                &["agy-neon", "codex"][..],
            ),
            (&[AGY_WITHOUT_NEON][..], false, &["codex"][..]),
        ] {
            with_agy_outputs(outputs, || async move {
                if stale {
                    load_catalog().unwrap();
                }
                let fixture = agy_fixture(true).await;
                let request = request_for(&fixture, "worker");

                fixture.ctx.admission.admit(&request).await.unwrap();

                let plan = plan_of(&fixture, &request.job_id).await;
                assert_eq!(target_ids(&plan), expected);
                assert_eq!(strings(&plan["selection"]["targets"]), expected);
            });
        }
    }

    #[test]
    fn admission_of_a_missing_agy_model_with_no_other_choice_is_unavailable() {
        for pinned in [false, true] {
            with_agy_outputs(&[AGY_WITHOUT_NEON], || async move {
                let fixture = agy_fixture(pinned).await;
                let mut request = request_for(&fixture, "worker");
                if pinned {
                    request.from_job = "old".to_owned();
                    request.target = "agy-neon".to_owned();
                }

                let error = error_of(&fixture, request).await;

                assert_eq!(error.code, ErrorCode::TargetsUnavailable);
                assert!(error.message.contains("agy-neon"), "{}", error.message);
                assert!(error.message.contains("Gemini 4 Neon"), "{}", error.message);
                assert_eq!(error.retry_after_s, Some(60));
            });
        }
    }

    #[test]
    fn admission_of_an_agy_level_that_the_catalog_lacks_lists_the_catalog_levels() {
        with_agy_outputs(&[AGY_WITH_NEON], || async {
            let fixture = agy_fixture(true).await;
            let request = SubmitRequest {
                reasoning: "xhigh".to_owned(),
                ..request_for(&fixture, "worker")
            };

            let error = error_of(&fixture, request).await;

            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains("agy-neon"), "{}", error.message);
            assert!(error.message.contains("Gemini 4 Neon"), "{}", error.message);
            assert!(
                error.message.contains("catalog levels: high"),
                "{}",
                error.message
            );
        });
    }
}
