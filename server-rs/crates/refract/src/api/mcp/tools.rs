//! The MCP tools submit, wait, cancel, answer, list, and
//! publish_progress, the tool list, and the argument guard of the error boundary.
//!
//! The tool list is the Python list, rendered once by `create_mcp().list_tools()`. Each description, schema, and
//! annotation is therefore the Python text. The handlers of the board tools sit in their own modules.

use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use refract_agent_cli::transport::BoxFuture;
use rmcp::model::Tool;
use serde_json::{Map, Value, json};
use tracing::Instrument;

use crate::api::mcp::listing::{agent_names, profiles_payload, steps_summary};
use crate::api::mcp::progress_validation::{validate_progress_steps, validate_progress_title};
use crate::api::mcp::responses::{
    RefractError, ToolError, ToolResult, cap_error_text, internal_error, json_text, render_payload,
    render_result,
};
use crate::config::catalog::CatalogError;
use crate::config::inspection::as_posix;
use crate::logging_setup::log_context;
use crate::models::{
    ApiError, ErrorCode, JobState, JobSummary, JobView, TERMINAL_STATES, UNKNOWN_JOB_MESSAGE,
};
use crate::runner::planning::PlanError;
use crate::runner::projects::project_root;
use crate::runner::submission::{SubmitRequest, plan_error, validate_review_of};
use crate::runtime::Runtime;
use crate::scheduling::cancellation::{CancelStatus, HOST_STOP_ACTION};
use crate::scheduling::waiting::validate_job_ids;
use crate::store::attempts::{TOKEN_COLUMNS, parse_steps, serialize as serialize_attempt};

/// The default wait of the tool, in seconds.
pub const MCP_WAIT_TIMEOUT_S: u64 = 3600;
/// The seconds between two progress heartbeats of a wait.
pub const MCP_HEARTBEAT_INTERVAL_S: f64 = 30.0;
const LIST_JOB_ID_ACTION: &str = "Call list with the project path and use a listed job ID.";
const FROM_JOB_CONFLICTS: [&str; 6] = [
    "prompt",
    "agent",
    "profile",
    "session",
    "review_of",
    "phase",
];

/// The tool list that Python serves, as compact JSON.
const TOOLS_JSON: &str = r####"[{"name":"submit","title":"Submit Job","description":"Queue a coding job in the project that contains path: its Git root inside Git, else the directory. Pass agent and a self-contained prompt. To run a terminal job again, pass from_job instead, and set only target, fresh, and reasoning. reasoning overrides the reasoning level for every attempt. review_of lists 1 to 16 terminal job IDs whose backend and model this job must not use. phase binds the job to that phase of the board whose slug equals session. Returns {job}.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"agent":{"default":"","description":"Agent name from list. Required without from_job.","title":"Agent","type":"string"},"prompt":{"default":"","description":"Self-contained instructions visible to the worker. Required without from_job.","title":"Prompt","type":"string"},"profile":{"default":"","description":"Profile name; empty uses the project's default.","title":"Profile","type":"string"},"session":{"default":"","description":"Session scope; empty uses the agent name.","title":"Session","type":"string"},"fresh":{"anyOf":[{"type":"boolean"},{"type":"null"}],"default":null,"description":"Start a new worker session instead of reusing the session. With from_job, empty copies the source job.","title":"Fresh"},"from_job":{"default":"","description":"Terminal job ID to copy. Excludes prompt, agent, profile, session, review_of, and phase.","title":"From Job","type":"string"},"target":{"default":"","description":"With from_job, the target to pin; empty uses the target after the source job's last attempt.","title":"Target","type":"string"},"review_of":{"default":[],"description":"Terminal job IDs whose attempted backend and model are excluded from this review job; 1 to 16 distinct IDs.","items":{"type":"string"},"title":"Review Of","type":"array"},"reasoning":{"default":"","description":"Reasoning level override for every attempt; empty uses the profile or target default, or copies the source override with from_job.","title":"Reasoning","type":"string"},"phase":{"anyOf":[{"minimum":1,"type":"integer"},{"type":"null"}],"default":null,"description":"Board phase number for the job; the board slug must equal session. With from_job, the source phase is copied.","title":"Phase"}},"required":["path"],"title":"submitArguments","type":"object"},"annotations":{"title":"Submit Job","readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true}},{"name":"wait","title":"Wait for Job","description":"Wait until one of 1 to 16 jobs finishes or asks a question. timeout_s=0 reads at once. A timeout on a running job is normal; call wait again with the same job_ids. Returns {job, result, truncated, result_path, pending_question, failure_kind, error, next_target, model, duration_ms, tokens, attempts, steps}. If truncated is true, read the full result at result_path.","inputSchema":{"properties":{"job_ids":{"description":"1 to 16 distinct job IDs returned by submit.","items":{"type":"string"},"title":"Job Ids","type":"array"},"timeout_s":{"default":3600,"description":"Wait duration in seconds; zero reads immediately.","maximum":3600,"minimum":0,"title":"Timeout S","type":"integer"}},"required":["job_ids"],"title":"waitArguments","type":"object"},"outputSchema":{"properties":{"job":{"additionalProperties":true,"title":"Job","type":"object"},"result":{"title":"Result","type":"string"},"truncated":{"title":"Truncated","type":"boolean"},"result_path":{"anyOf":[{"type":"string"},{"type":"null"}],"title":"Result Path"},"pending_question":{"anyOf":[{"additionalProperties":true,"type":"object"},{"type":"null"}],"title":"Pending Question"},"failure_kind":{"anyOf":[{"type":"string"},{"type":"null"}],"title":"Failure Kind"},"error":{"anyOf":[{"type":"string"},{"type":"null"}],"title":"Error"},"next_target":{"anyOf":[{"type":"string"},{"type":"null"}],"title":"Next Target"},"model":{"anyOf":[{"type":"string"},{"type":"null"}],"title":"Model"},"duration_ms":{"anyOf":[{"type":"integer"},{"type":"null"}],"title":"Duration Ms"},"tokens":{"additionalProperties":true,"title":"Tokens","type":"object"},"steps":{"title":"Steps"},"attempts":{"items":{"additionalProperties":true,"type":"object"},"title":"Attempts","type":"array"}},"required":["job","result","truncated","result_path","pending_question","failure_kind","error","next_target","model","duration_ms","tokens","steps","attempts"],"title":"WaitOutput","type":"object"},"annotations":{"title":"Wait for Job","readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}},{"name":"cancel","title":"Cancel Job","description":"Cancel a queued or running job. Returns {job, cancel_status}. cancel_status is terminated for a queued job, requested for a running job, and already_terminal for a finished job, which stays unchanged.","inputSchema":{"properties":{"job_id":{"description":"Job ID returned by submit.","minLength":1,"title":"Job Id","type":"string"}},"required":["job_id"],"title":"cancelArguments","type":"object"},"annotations":{"title":"Cancel Job","readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}},{"name":"answer","title":"Answer Job Question","description":"Send an answer of up to 8192 characters to the pending question of a running job. Returns {job}.","inputSchema":{"properties":{"job_id":{"description":"Job ID returned by submit.","minLength":1,"title":"Job Id","type":"string"},"answer":{"description":"Answer to deliver to the running worker.","maxLength":8192,"minLength":1,"title":"Answer","type":"string"},"question_id":{"default":"","description":"Question ID from the wait result pending_question; a different open question returns invalid_state.","title":"Question Id","type":"string"}},"required":["job_id","answer"],"title":"answerArguments","type":"object"},"annotations":{"title":"Answer Job Question","readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false}},{"name":"list","title":"List Jobs","description":"List the active and recent jobs, the agent names, and the profiles for the project that contains path. agents lists each name that a profile maps. profiles.issues lists each profile entry that the config loader dropped. Returns {active, recent, agents, profiles}.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"}},"required":["path"],"title":"list_jobsArguments","type":"object"},"outputSchema":{"properties":{"active":{"items":{"additionalProperties":true,"type":"object"},"title":"Active","type":"array"},"recent":{"items":{"additionalProperties":true,"type":"object"},"title":"Recent","type":"array"},"agents":{"items":{"type":"string"},"title":"Agents","type":"array"},"profiles":{"additionalProperties":true,"title":"Profiles","type":"object"}},"required":["active","recent","agents","profiles"],"title":"ListOutput","type":"object"},"annotations":{"title":"List Jobs","readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}},{"name":"publish_progress","title":"Publish Coordinator Progress","description":"Hook only. The Claude Code progress hook calls this tool to publish the Coordinator checklist. Do not call it. Returns {ok}.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"title":{"description":"Non-blank heading without control characters, at most 80 characters.","title":"Title","type":"string"},"steps":{"description":"1 to 12 checklist items, each with title and status (pending, in_progress, done, skipped, failed).","items":{"additionalProperties":true,"type":"object"},"title":"Steps","type":"array"}},"required":["path","title","steps"],"title":"publish_progressArguments","type":"object"},"annotations":{"title":"Publish Coordinator Progress","readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}},{"name":"board_read","title":"Read Board","description":"Read the plan boards of the project that contains path. Without slug, returns {boards}. With slug, returns {board, checkpoints, debt, posts, next_after, truncated, result_path}: the board state, phases, claims, and debt rows, and up to limit post headers with an ID above after. A header has id, phase, kind, author_kind, author_job_id, mentions, created_at, size_bytes, and first_line, and no body. phase limits the phases, claims, checkpoints, debt, and posts to one phase. post_ids lists at most 20 post IDs and returns {posts, truncated, result_path} with the full body of each; it ignores phase, after, and limit. view=journal with phase returns {phase, jobs, posts, truncated, result_path}: the phase row, the jobs of the phase, and the phase post headers. If truncated is true, read the full page at result_path, a .json file. Read the next page with after=next_after.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"slug":{"default":"","description":"Plan slug; empty lists the boards of the project.","title":"Slug","type":"string"},"phase":{"anyOf":[{"minimum":1,"type":"integer"},{"type":"null"}],"default":null,"description":"Phase number that limits the response to one phase.","title":"Phase"},"after":{"default":0,"description":"Return only posts with an ID above this value.","minimum":0,"title":"After","type":"integer"},"limit":{"default":50,"description":"Maximum number of posts, 1 to 200.","maximum":200,"minimum":1,"title":"Limit","type":"integer"},"post_ids":{"default":[],"description":"Post IDs to read in full, at most 20. Ignores phase, after, and limit.","items":{"minimum":1,"type":"integer"},"title":"Post Ids","type":"array"},"view":{"default":"","description":"Empty for the board, or journal with phase for the phase journal.","enum":["","journal"],"title":"View","type":"string"}},"required":["path"],"title":"board_readArguments","type":"object"},"annotations":{"title":"Read Board","readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}},{"name":"board_write","title":"Write Board","description":"Change a plan board. op=create takes data {phases: [{number, title, files, depends_on}]} and ignores expected_revision. op=state takes data {status, state}. op=phase takes data {number} plus the phase fields to set: title, status, files, depends_on, base_checkpoint, impl_checkpoint, impl_job, review_job, summary, spec_status, and quality_status, which take PASS, PASS_WITH_DEBT, FAIL, or null. Complete a phase with op=phase, status=done, and summary. op=claims takes data {claims: {\"<phase>\": [paths]}} and replaces the claims of each listed phase. op=release takes data {phase}. op=debt_add takes data {phase, item, owner} and op=debt_remove takes data {id}; board_read lists the debt rows. op=state rejects the keys debt and completed_phases. Every other op needs expected_revision from board_read; a stale revision returns invalid_state. Returns {board}.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"slug":{"description":"Plan slug, lowercase kebab-case.","minLength":1,"title":"Slug","type":"string"},"op":{"description":"create, state, phase, claims, release, debt_add, or debt_remove.","enum":["create","state","phase","claims","release","debt_add","debt_remove"],"title":"Op","type":"string"},"data":{"additionalProperties":true,"description":"Operation data, as the tool description gives for each op.","title":"Data","type":"object"},"expected_revision":{"default":0,"description":"Board revision from board_read; op=create ignores it.","minimum":0,"title":"Expected Revision","type":"integer"}},"required":["path","slug","op","data"],"title":"board_writeArguments","type":"object"},"annotations":{"title":"Write Board","readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false}},{"name":"board_post","title":"Post to Board","description":"Append a Coordinator post to a plan board. kind is prompt, note, journal, review, message, decision, or result. The server writes question and answer posts. mentions lists phase:<N>, job:<id>, role:<name>, or all. body is at most 65536 UTF-8 bytes. Returns {post}.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"slug":{"description":"Plan slug.","minLength":1,"title":"Slug","type":"string"},"kind":{"description":"prompt, note, journal, review, message, decision, or result.","enum":["prompt","note","journal","review","message","decision","result","question","answer"],"title":"Kind","type":"string"},"body":{"description":"Post text, at most 65536 UTF-8 bytes.","minLength":1,"title":"Body","type":"string"},"phase":{"anyOf":[{"minimum":1,"type":"integer"},{"type":"null"}],"default":null,"description":"Phase number of the post; empty for the whole board.","title":"Phase"},"mentions":{"default":[],"description":"Mention targets: phase:<N>, job:<id>, role:<name>, or all.","items":{"type":"string"},"maxItems":32,"title":"Mentions","type":"array"}},"required":["path","slug","kind","body"],"title":"board_postArguments","type":"object"},"annotations":{"title":"Post to Board","readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false}},{"name":"checkpoint","title":"Checkpoint Project Files","description":"Capture, diff, or restore project files for a plan board. op=capture stores a snapshot with label and phase and returns {checkpoint}. op=diff compares checkpoint IDs base and target, writes a patch file, and returns {changed, unclaimed, patch_path, note}; each changed path names the phase whose claim covers it, or null. A changed path that matches [checkpoint] patch_exclude has patch_excluded true and one line, no text, in the patch. op=restore makes the paths match checkpoint target in the checkout, refuses unless they match checkpoint expected now or while a checkout job is queued or running, and returns {pre_restore, written}. paths limits diff and restore.","inputSchema":{"properties":{"path":{"description":"Absolute or home-relative project directory; inside Git, Refract uses the Git root.","minLength":1,"title":"Path","type":"string"},"slug":{"description":"Plan slug.","minLength":1,"title":"Slug","type":"string"},"op":{"description":"capture, diff, or restore.","enum":["capture","diff","restore"],"title":"Op","type":"string"},"phase":{"anyOf":[{"minimum":1,"type":"integer"},{"type":"null"}],"default":null,"description":"Phase number of a capture or a restore; empty for the whole plan.","title":"Phase"},"label":{"default":"","description":"Capture label, such as base, candidate, or accepted.","maxLength":64,"title":"Label","type":"string"},"base":{"default":"","description":"op=diff: the older checkpoint ID.","title":"Base","type":"string"},"target":{"default":"","description":"op=diff: the newer checkpoint ID. op=restore: the checkpoint to restore.","title":"Target","type":"string"},"expected":{"default":"","description":"op=restore: the checkpoint that the paths must match now.","title":"Expected","type":"string"},"paths":{"default":[],"description":"Project-relative files or directories that limit diff and restore.","items":{"type":"string"},"maxItems":256,"title":"Paths","type":"array"}},"required":["path","slug","op"],"title":"checkpointArguments","type":"object"},"annotations":{"title":"Checkpoint Project Files","readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":false}}]"####;

/// The tools, parsed once.
pub fn tool_definitions() -> &'static [Tool] {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(TOOLS_JSON).expect("the embedded tool list is valid"))
}

/// The raw tool list, with the input schemas that the argument guard reads.
fn raw_tools() -> &'static [Value] {
    static RAW: OnceLock<Vec<Value>> = OnceLock::new();
    RAW.get_or_init(|| serde_json::from_str(TOOLS_JSON).expect("the embedded tool list is valid"))
}

/// The input schema of the tool, or None for an unknown tool.
pub fn input_schema(name: &str) -> Option<&'static Map<String, Value>> {
    raw_tools()
        .iter()
        .find(|tool| tool["name"] == name)
        .and_then(|tool| tool["inputSchema"].as_object())
}

/// Sends the progress notifications of one call.
pub trait ProgressSink: Send + Sync {
    fn report(&self, progress: f64, message: String) -> BoxFuture<'_, ()>;
}

/// What a tool handler needs from the request.
#[derive(Clone)]
pub struct ToolContext {
    pub runtime: Arc<Runtime>,
    /// The JSON-RPC request ID as text.
    pub request_id: String,
    /// Sends progress notifications. None when the client sent no progress token.
    pub progress: Option<Arc<dyn ProgressSink>>,
    /// The time between two heartbeats of a wait.
    pub heartbeat: Duration,
}

impl ToolContext {
    pub fn new(runtime: Arc<Runtime>, request_id: impl Into<String>) -> Self {
        Self {
            runtime,
            request_id: request_id.into(),
            progress: None,
            heartbeat: Duration::from_secs_f64(MCP_HEARTBEAT_INTERVAL_S),
        }
    }

    pub fn internal_error(&self) -> ToolError {
        internal_error(&self.request_id).into()
    }
}

// ---- argument access -------------------------------------------------------------------------------------------

/// A string argument, or "" when it is absent or null.
pub fn str_arg<'a>(args: &'a Map<String, Value>, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn opt_i64(args: &Map<String, Value>, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

pub fn opt_bool(args: &Map<String, Value>, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

pub fn string_list(args: &Map<String, Value>, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub fn int_list(args: &Map<String, Value>, key: &str) -> Vec<i64> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

// ---- argument guard --------------------------------------------------------------------------------------------

fn integer_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

/// True when `value` satisfies the JSON schema `spec`. The checks are strict: a number is not a string, a
/// float is not an integer, and a boolean is not an integer. Pydantic and the raw guard of Python agree with this.
fn satisfies(spec: &Value, value: &Value) -> bool {
    if let Some(options) = spec.get("anyOf").and_then(Value::as_array) {
        return options.iter().any(|option| satisfies(option, value));
    }
    if let Some(allowed) = spec.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return false;
    }
    let bound = |key: &str| {
        spec.get(key)
            .and_then(Value::as_u64)
            .map(|bound| bound as usize)
    };
    match spec.get("type").and_then(Value::as_str) {
        Some("string") => {
            let Some(text) = value.as_str() else {
                return false;
            };
            let length = text.chars().count();
            bound("minLength").is_none_or(|minimum| length >= minimum)
                && bound("maxLength").is_none_or(|maximum| length <= maximum)
        }
        Some("integer") => {
            let Some(number) = integer_of(value) else {
                return false;
            };
            spec.get("minimum")
                .and_then(Value::as_i64)
                .is_none_or(|minimum| number >= minimum)
                && spec
                    .get("maximum")
                    .and_then(Value::as_i64)
                    .is_none_or(|maximum| number <= maximum)
        }
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        Some("array") => {
            let Some(items) = value.as_array() else {
                return false;
            };
            bound("minItems").is_none_or(|minimum| items.len() >= minimum)
                && bound("maxItems").is_none_or(|maximum| items.len() <= maximum)
                && spec
                    .get("items")
                    .is_none_or(|item_spec| items.iter().all(|item| satisfies(item_spec, item)))
        }
        Some("object") => value.is_object(),
        _ => true,
    }
}

/// True when `arguments` do not satisfy the input `schema`: an unknown name, a missing required name, a wrong
/// type, or a value outside a bound, a length, or an enum.
pub fn argument_error(schema: &Map<String, Value>, arguments: &Map<String, Value>) -> bool {
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    if arguments.keys().any(|name| !properties.contains_key(name)) {
        return true;
    }
    let required = schema.get("required").and_then(Value::as_array);
    if required.is_some_and(|names| {
        names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| !arguments.contains_key(name))
    }) {
        return true;
    }
    arguments
        .iter()
        .any(|(name, value)| !satisfies(&properties[name], value))
}

// ---- logging ---------------------------------------------------------------------------------------------------

/// Run one handler inside the request log context and log its start and its outcome.
pub async fn logged_request(
    operation: &str,
    ctx: &ToolContext,
    handler: impl Future<Output = ToolResult>,
) -> ToolResult {
    let span = log_context(&[("request_id", ctx.request_id.as_str())]);
    async {
        let started = Instant::now();
        if operation == "wait" {
            tracing::info!(
                event = "mcp.request_started",
                operation,
                progress_token_present = ctx.progress.is_some(),
                "MCP tool request started"
            );
        } else {
            tracing::info!(
                event = "mcp.request_started",
                operation,
                "MCP tool request started"
            );
        }
        let result = handler.await;
        let duration_ms = (started.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
        match &result {
            Ok(_) => tracing::info!(
                event = "mcp.request_finished",
                operation,
                outcome = "success",
                duration_ms,
                "MCP tool request finished"
            ),
            Err(error) => tracing::warn!(
                event = "mcp.request_finished",
                operation,
                outcome = "failed",
                duration_ms,
                error_type = error.kind(),
                "MCP tool request finished"
            ),
        }
        result
    }
    .instrument(span)
    .await
}

// ---- shared helpers --------------------------------------------------------------------------------------------

fn unknown_job() -> ApiError {
    ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE).with_next_action(LIST_JOB_ID_ACTION)
}

/// The summary of a job in the project at `project_root`.
pub fn job_summary(job: &JobView, project_root: &str) -> Value {
    let summary = JobSummary {
        id: job.id.clone(),
        project: project_root.to_owned(),
        agent: job.agent.clone(),
        profile: job.profile.clone(),
        target_id: job.target_id.clone(),
        session: job.session.clone(),
        state: job.state,
        from_job: job.from_job.clone(),
        reasoning: job.reasoning.clone(),
        phase: job.phase,
        created_at: job.created_at.clone(),
        updated_at: job.updated_at.clone(),
    };
    serde_json::to_value(summary).unwrap_or(Value::Null)
}

/// The summary of `job`, with the root of its project.
pub async fn job_payload(runtime: &Runtime, job: &JobView) -> Result<Value, ToolError> {
    let project = runtime.database.project(&job.project_id).await?;
    Ok(job_summary(
        job,
        project.as_ref().map_or("", |project| project.root.as_str()),
    ))
}

fn is_terminal(state: JobState) -> bool {
    TERMINAL_STATES.contains(&state)
}

/// The first job of `snapshot` that is terminal or has an open question.
pub fn ready_wait_job(snapshot: &[(Option<JobView>, bool)]) -> Option<&JobView> {
    snapshot.iter().find_map(|(job, question)| {
        job.as_ref()
            .filter(|job| is_terminal(job.state) || *question)
    })
}

/// The flat `wait` payload, truncated to the byte limit with the full text in `result_path`.
pub async fn job_response(
    runtime: &Runtime,
    job: &JobView,
    attempts: bool,
    structured: bool,
) -> ToolResult {
    let terminal = is_terminal(job.state);
    let full = if terminal {
        job.result.text.as_str()
    } else {
        ""
    };
    let failed = terminal && job.state != JobState::Succeeded && !job.result.error.is_empty();
    let pending = runtime.ask_registry.get_pending(&job.id).await?;
    let job_value = job_payload(runtime, job).await?;
    let attempt_rows = runtime.database.job_attempts(&job.id).await?;
    let latest_steps = attempt_rows
        .last()
        .and_then(|row| parse_steps(row.get("steps").and_then(Value::as_str)))
        .unwrap_or(Value::Null);
    let tokens: Map<String, Value> = match job
        .result
        .tokens
        .as_ref()
        .filter(|tokens| !tokens.is_empty())
    {
        Some(tokens) => tokens
            .iter()
            .map(|(key, value)| (key.clone(), value.map_or(Value::Null, Value::from)))
            .collect(),
        None => TOKEN_COLUMNS
            .iter()
            .map(|(key, _)| ((*key).to_owned(), Value::Null))
            .collect(),
    };
    let mut payload = Map::new();
    payload.insert("job".into(), job_value);
    payload.insert("result".into(), json!(full));
    payload.insert("truncated".into(), json!(false));
    payload.insert("result_path".into(), Value::Null);
    payload.insert(
        "pending_question".into(),
        pending.map_or(
            Value::Null,
            |pending| json!({"question_id": pending.question_id, "text": pending.text}),
        ),
    );
    payload.insert("failure_kind".into(), json!(job.result.failure_kind));
    payload.insert(
        "error".into(),
        if failed {
            json!(cap_error_text(&job.result.error))
        } else {
            Value::Null
        },
    );
    payload.insert("next_target".into(), json!(job.result.next_target));
    payload.insert("model".into(), json!(job.result.model));
    payload.insert("duration_ms".into(), json!(job.result.duration_ms));
    payload.insert("tokens".into(), Value::Object(tokens));
    payload.insert("steps".into(), latest_steps);
    if attempts {
        payload.insert(
            "attempts".into(),
            Value::Array(
                attempt_rows
                    .iter()
                    .map(|row| Value::Object(serialize_attempt(row)))
                    .collect(),
            ),
        );
    }
    render_result(
        &payload,
        full,
        runtime.database.results_dir(),
        &job.id,
        structured,
    )
}

/// The error of a catalog that cannot load, as the API error of its planning failure.
pub fn catalog_error(error: CatalogError) -> ApiError {
    match error {
        CatalogError::Config(error) => plan_error(&PlanError::Load(error)),
        CatalogError::Message(message) => plan_error(&PlanError::Invalid(message)),
    }
}

/// The catalog of the project at `root`.
pub async fn project_catalog(
    runtime: &Arc<Runtime>,
    root: &str,
) -> Result<Arc<crate::config::Config>, ApiError> {
    let catalogs = runtime.catalogs.clone();
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut guard = catalogs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.for_root(Path::new(&root)).map_err(catalog_error)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
}

// ---- submit ----------------------------------------------------------------------------------------------------

pub async fn submit(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let from_job = str_arg(&args, "from_job");
    let target = str_arg(&args, "target");
    if !from_job.is_empty() {
        let truthy = |name: &str| match args.get(name) {
            Some(Value::String(text)) => !text.is_empty(),
            Some(Value::Array(items)) => !items.is_empty(),
            Some(Value::Null) | None => false,
            Some(_) => true,
        };
        let given: Vec<&str> = FROM_JOB_CONFLICTS
            .iter()
            .copied()
            .filter(|name| truthy(name))
            .collect();
        if !given.is_empty() {
            return Err(RefractError::invalid_request(
                format!("from_job cannot be combined with {}.", given.join(", ")),
                "Pass either from_job, with optional target, fresh, and reasoning, or agent and prompt.",
            )
            .into());
        }
    } else if !target.is_empty() {
        return Err(RefractError::invalid_request(
            "target requires from_job.",
            "Pass from_job with target, or remove target.",
        )
        .into());
    }
    let review_ids = validate_review_of(&string_list(&args, "review_of"))?;
    let project = runtime.resolve_project(str_arg(&args, "path")).await?;
    let fresh = opt_bool(&args, "fresh");
    let reasoning = str_arg(&args, "reasoning");
    let submission = if from_job.is_empty() {
        let mut request = SubmitRequest::new(
            project.id.clone(),
            str_arg(&args, "agent"),
            str_arg(&args, "prompt"),
        );
        request.profile = str_arg(&args, "profile").to_owned();
        request.session = str_arg(&args, "session").to_owned();
        request.fresh = fresh.unwrap_or(false);
        request.review_of = review_ids;
        request.reasoning = reasoning.to_owned();
        request.phase = opt_i64(&args, "phase");
        runtime.submit(request).await?
    } else {
        runtime
            .submit_from_job(
                from_job,
                &project.id,
                target,
                fresh,
                (!reasoning.is_empty()).then(|| reasoning.to_owned()),
            )
            .await?
    };
    let Some(job) = submission.job else {
        return Err(ctx.internal_error());
    };
    let next_action = format!(
        "Use job ID {} with wait or list; do not submit the same work again.",
        job.id
    );
    Ok(render_payload(
        &json!({"job": job_summary(&job, &project.root)}),
        Some(("Job submission", &job.id, &next_action)),
        false,
    )?)
}

// ---- wait ------------------------------------------------------------------------------------------------------

async fn report_progress(ctx: &ToolContext, job: &JobView, progress: f64) {
    if let Some(sink) = &ctx.progress {
        sink.report(progress, json_text(&json!({"state": job.state.as_str()})))
            .await;
    }
}

/// Aborts the task when the guard drops, so a cancelled request leaves no wait behind.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Wait for the first ready job, reporting a heartbeat for the first ID. Return the job to render.
async fn wait_with_progress(
    ctx: &ToolContext,
    job_ids: &[String],
    timeout_s: u64,
) -> Result<JobView, ToolError> {
    let interval = if ctx.heartbeat.is_zero() {
        Duration::from_secs(30)
    } else {
        ctx.heartbeat
    };
    let runtime = ctx.runtime.clone();
    let ids = job_ids.to_vec();
    let mut task = AbortOnDrop(tokio::spawn(async move {
        runtime.wait(&ids, Duration::from_secs(timeout_s)).await
    }));
    let mut progress = 0.0;
    loop {
        tokio::select! {
            joined = &mut task.0 => {
                return match joined {
                    Ok(result) => Ok(result?.job),
                    Err(error) => Err(ToolError::Internal(format!("wait task failed: {error}"))),
                };
            }
            () = tokio::time::sleep(interval) => {
                let refreshed = ctx.runtime.database.job(&job_ids[0]).await?.ok_or_else(unknown_job)?;
                if is_terminal(refreshed.state) {
                    return Ok(refreshed);
                }
                progress += 1.0;
                report_progress(ctx, &refreshed, progress).await;
            }
        }
    }
}

pub async fn wait(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let ids = validate_job_ids(&string_list(&args, "job_ids"))?;
    let timeout_s =
        opt_i64(&args, "timeout_s").map_or(MCP_WAIT_TIMEOUT_S, |value| value.max(0) as u64);
    let mut jobs = Vec::with_capacity(ids.len());
    for job_id in &ids {
        jobs.push(
            runtime
                .database
                .job(job_id)
                .await?
                .ok_or_else(unknown_job)?,
        );
    }
    let snapshot: Vec<(Option<JobView>, bool)> =
        jobs.iter().cloned().map(|job| (Some(job), false)).collect();
    let mut job = ready_wait_job(&snapshot).unwrap_or(&jobs[0]).clone();
    report_progress(&ctx, &jobs[0], 0.0).await;
    if !is_terminal(job.state) && timeout_s > 0 {
        job = wait_with_progress(&ctx, &ids, timeout_s).await?;
    }
    let current = runtime
        .database
        .job(&job.id)
        .await?
        .ok_or_else(unknown_job)?;
    job_response(runtime, &current, true, true).await
}

// ---- cancel, answer, list, publish_progress --------------------------------------------------------------------

pub async fn cancel(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let job_id = str_arg(&args, "job_id");
    let status = runtime.cancel_job(job_id).await?;
    let Some(current) = runtime.database.job(job_id).await? else {
        return Err(ctx.internal_error());
    };
    let mut payload =
        json!({"job": job_payload(runtime, &current).await?, "cancel_status": status.as_str()});
    let next_action = if status == CancelStatus::Terminated && runtime.is_host_job(job_id).await? {
        // Only the host can stop its agent, so the response itself says so.
        payload["next_action"] = HOST_STOP_ACTION.into();
        format!("{HOST_STOP_ACTION} Do not cancel job {job_id} again.")
    } else {
        format!(
            "Inspect job {job_id} with wait and timeout_s=0; cancellation was applied and must not be repeated blindly."
        )
    };
    Ok(render_payload(
        &payload,
        Some(("Job cancellation", job_id, &next_action)),
        false,
    )?)
}

pub async fn answer(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let job_id = str_arg(&args, "job_id");
    let question_id = str_arg(&args, "question_id");
    runtime
        .job_answer(
            job_id,
            str_arg(&args, "answer"),
            (!question_id.is_empty()).then_some(question_id),
            "coordinator",
        )
        .await?;
    let Some(current) = runtime.database.job(job_id).await? else {
        return Err(ctx.internal_error());
    };
    let next_action = format!("Use job ID {job_id} with wait; do not repeat the answer blindly.");
    Ok(render_payload(
        &json!({"job": job_payload(runtime, &current).await?}),
        Some(("Job answer", job_id, &next_action)),
        false,
    )?)
}

pub async fn list_jobs(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let project = runtime.resolve_project(str_arg(&args, "path")).await?;
    let (active, recent, _older) = runtime.database.job_overview(&project.id, 10).await?;
    let catalog = project_catalog(runtime, &project.root).await?;
    let mut active_rows = Vec::with_capacity(active.len());
    for record in &active {
        let view = runtime.database.job_view(record)?;
        let mut summary = job_summary(&view, &project.root);
        if let Value::Object(object) = &mut summary {
            object.insert(
                "steps".into(),
                steps_summary(record.get("steps").and_then(Value::as_str)),
            );
        }
        active_rows.push(summary);
    }
    let mut recent_rows = Vec::with_capacity(recent.len());
    for record in &recent {
        recent_rows.push(job_summary(
            &runtime.database.job_view(record)?,
            &project.root,
        ));
    }
    let mut payload = Map::new();
    payload.insert("active".into(), Value::Array(active_rows));
    payload.insert("recent".into(), Value::Array(recent_rows));
    payload.insert("agents".into(), json!(agent_names(&catalog)));
    let payload = profiles_payload(payload, &catalog);
    Ok(render_payload(&Value::Object(payload), None, true)?)
}

pub async fn publish_progress(ctx: ToolContext, args: Map<String, Value>) -> ToolResult {
    let runtime = &ctx.runtime;
    let title = validate_progress_title(args.get("title").unwrap_or(&Value::Null), "title")?;
    let steps = validate_progress_steps(args.get("steps").unwrap_or(&Value::Null))?;
    let path = str_arg(&args, "path").to_owned();
    let root = tokio::task::spawn_blocking(move || project_root(&path))
        .await
        .map_err(|error| ToolError::Internal(error.to_string()))??;
    runtime.publish_progress(&as_posix(&root), &title, &steps, None);
    Ok(render_payload(&json!({"ok": true}), None, false)?)
}

// ---- dispatch --------------------------------------------------------------------------------------------------

/// Names of the tools that the daemon serves, in list order.
pub fn tool_names() -> Vec<&'static str> {
    raw_tools()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

/// Run the tool `name`. None when no tool has that name. The arguments passed the guard already.
pub async fn call(ctx: ToolContext, name: &str, args: Map<String, Value>) -> Option<ToolResult> {
    use crate::api::mcp::{board, board_checkpoint};
    let operation = name.to_owned();
    let known: HashSet<&str> = tool_names().into_iter().collect();
    if !known.contains(name) {
        return None;
    }
    let handler_ctx = ctx.clone();
    let result = match name {
        "submit" => logged_request(&operation, &ctx, submit(handler_ctx, args)).await,
        "wait" => logged_request(&operation, &ctx, wait(handler_ctx, args)).await,
        "cancel" => logged_request(&operation, &ctx, cancel(handler_ctx, args)).await,
        "answer" => logged_request(&operation, &ctx, answer(handler_ctx, args)).await,
        "list" => logged_request(&operation, &ctx, list_jobs(handler_ctx, args)).await,
        "publish_progress" => {
            logged_request(&operation, &ctx, publish_progress(handler_ctx, args)).await
        }
        "board_read" => {
            logged_request(&operation, &ctx, board::board_read(handler_ctx, args)).await
        }
        "board_write" => {
            logged_request(&operation, &ctx, board::board_write(handler_ctx, args)).await
        }
        "board_post" => {
            logged_request(&operation, &ctx, board::board_post(handler_ctx, args)).await
        }
        "checkpoint" => {
            logged_request(
                &operation,
                &ctx,
                board_checkpoint::checkpoint(handler_ctx, args),
            )
            .await
        }
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn schema(name: &str) -> &'static Map<String, Value> {
        input_schema(name).unwrap()
    }

    #[test]
    fn the_tool_list_has_the_ten_tools_in_order() {
        assert_eq!(
            tool_names(),
            [
                "submit",
                "wait",
                "cancel",
                "answer",
                "list",
                "publish_progress",
                "board_read",
                "board_write",
                "board_post",
                "checkpoint"
            ]
        );
        assert_eq!(tool_definitions().len(), 10);
    }

    #[test]
    fn the_parsed_tools_serialize_back_to_the_embedded_python_json() {
        let expected: Value = serde_json::from_str(TOOLS_JSON).unwrap();
        let served = serde_json::to_value(tool_definitions()).unwrap();
        assert_eq!(served, expected);
        assert_eq!(
            json_text(&served),
            json_text(&expected),
            "key order is the Python order"
        );
    }

    #[test]
    fn a_description_is_the_python_text() {
        let tools = tool_definitions();
        let cancel = tools.iter().find(|tool| tool.name == "cancel").unwrap();
        assert_eq!(
            cancel.description.as_deref(),
            Some(
                "Cancel a queued or running job. Returns {job, cancel_status}. cancel_status is terminated for a queued job, requested for a running job, and already_terminal for a finished job, which stays unchanged."
            )
        );
        let answer = tools.iter().find(|tool| tool.name == "answer").unwrap();
        assert_eq!(
            answer.description.as_deref(),
            Some(
                "Send an answer of up to 8192 characters to the pending question of a running job. Returns {job}."
            )
        );
    }

    #[test]
    fn only_list_and_wait_declare_an_output_schema() {
        for tool in tool_definitions() {
            let structured = tool.name == "list" || tool.name == "wait";
            assert_eq!(tool.output_schema.is_some(), structured, "{}", tool.name);
        }
    }

    #[test]
    fn the_guard_accepts_a_valid_call_and_rejects_each_kind_of_fault() {
        let wait = schema("wait");
        assert!(!argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": 5}))
        ));
        assert!(!argument_error(wait, &object(json!({"job_ids": ["a"]}))));
        // unknown name, missing required name, wrong types, bounds
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "extra": 1}))
        ));
        assert!(argument_error(wait, &object(json!({"timeout_s": 5}))));
        assert!(argument_error(wait, &object(json!({"job_ids": "a"}))));
        assert!(argument_error(wait, &object(json!({"job_ids": [1]}))));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": "5"}))
        ));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": 5.5}))
        ));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": true}))
        ));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": 3601}))
        ));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": -1}))
        ));
        assert!(argument_error(
            wait,
            &object(json!({"job_ids": ["a"], "timeout_s": null}))
        ));
    }

    #[test]
    fn the_guard_checks_lengths_enums_and_nullable_fields() {
        let submit = schema("submit");
        assert!(!argument_error(
            submit,
            &object(json!({"path": "p", "fresh": null, "phase": null}))
        ));
        assert!(!argument_error(
            submit,
            &object(json!({"path": "p", "fresh": true, "phase": 2}))
        ));
        assert!(argument_error(submit, &object(json!({"path": ""}))));
        assert!(argument_error(submit, &object(json!({"path": null}))));
        assert!(argument_error(
            submit,
            &object(json!({"path": "p", "phase": 0}))
        ));
        assert!(argument_error(
            submit,
            &object(json!({"path": "p", "fresh": 1}))
        ));
        assert!(argument_error(
            submit,
            &object(json!({"path": "p", "review_of": "x"}))
        ));
        let board_write = schema("board_write");
        let good = json!({"path": "p", "slug": "s", "op": "create", "data": {}});
        assert!(!argument_error(board_write, &object(good)));
        let bad_op = json!({"path": "p", "slug": "s", "op": "nope", "data": {}});
        assert!(argument_error(board_write, &object(bad_op)));
        let answer = schema("answer");
        let long = json!({"job_id": "j", "answer": "a".repeat(8193)});
        assert!(argument_error(answer, &object(long)));
        let limit = json!({"job_id": "j", "answer": "a".repeat(8192)});
        assert!(!argument_error(answer, &object(limit)));
        let mentions = schema("board_post");
        let many: Vec<String> = (0..33).map(|index| format!("phase:{index}")).collect();
        assert!(argument_error(
            mentions,
            &object(
                json!({"path": "p", "slug": "s", "kind": "note", "body": "b", "mentions": many})
            )
        ));
        let ids = schema("board_read");
        assert!(argument_error(
            ids,
            &object(json!({"path": "p", "post_ids": [0]}))
        ));
        assert!(!argument_error(
            ids,
            &object(json!({"path": "p", "post_ids": [1, 2], "view": "journal"}))
        ));
        assert!(argument_error(
            ids,
            &object(json!({"path": "p", "view": "other"}))
        ));
    }

    #[test]
    fn an_unknown_tool_has_no_schema() {
        assert!(input_schema("nope").is_none());
    }

    #[test]
    fn the_job_summary_keeps_the_python_key_order() {
        let job = crate::api::mcp::tools::tests_support::job("job-1");
        let summary = job_summary(&job, "C:/repo");
        let keys: Vec<&str> = summary
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "project",
                "agent",
                "profile",
                "target_id",
                "session",
                "state",
                "from_job",
                "reasoning",
                "phase",
                "created_at",
                "updated_at"
            ]
        );
        assert_eq!(summary["project"], "C:/repo");
        assert_eq!(summary["state"], "running");
    }

    #[test]
    fn the_first_ready_job_is_terminal_or_has_a_question() {
        let mut running = tests_support::job("a");
        running.state = JobState::Running;
        let mut done = tests_support::job("b");
        done.state = JobState::Succeeded;
        assert!(ready_wait_job(&[(Some(running.clone()), false)]).is_none());
        assert_eq!(
            ready_wait_job(&[(Some(running.clone()), true)]).unwrap().id,
            "a"
        );
        assert_eq!(
            ready_wait_job(&[(None, true), (Some(running), false), (Some(done), false)])
                .unwrap()
                .id,
            "b"
        );
    }
}

#[cfg(test)]
mod runtime_cases {
    //! The tool handlers over a real runtime with closure drivers.

    use std::sync::Mutex;

    use super::*;
    use crate::api::mcp::responses::{ERROR_CUT_MARKER, MAX_RESPONSE_BYTES, envelope_bytes};
    use crate::runner::drivers::{DriverOutcome, DriverResult};
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::store::attempts::AttemptOutcome;
    use crate::store::jobs::FinishJob;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn context(harness: &Harness) -> ToolContext {
        ToolContext::new(harness.runtime.clone(), "req-1")
    }

    fn repo(harness: &Harness) -> String {
        harness
            .dir
            .path()
            .join("repo")
            .to_string_lossy()
            .into_owned()
    }

    fn parsed(result: ToolResult) -> Value {
        serde_json::from_str(&result.unwrap()).unwrap()
    }

    async fn wait_now(harness: &Harness, job_id: &str) -> Value {
        let arguments = args(json!({"job_ids": [job_id], "timeout_s": 0}));
        parsed(wait(context(harness), arguments).await)
    }

    async fn listed(harness: &Harness) -> Value {
        let arguments = args(json!({"path": repo(harness)}));
        parsed(list_jobs(context(harness), arguments).await)
    }

    fn row<'a>(payload: &'a Value, group: &str, job_id: &str) -> &'a Map<String, Value> {
        payload[group]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == job_id)
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{job_id} is not in {group}: {payload}"))
    }

    /// What the sink does after it records the third heartbeat.
    #[derive(Clone, Copy)]
    enum AfterThird {
        Nothing,
        FinishJob,
        DeleteJob,
    }

    struct Recorder {
        reports: Mutex<Vec<(f64, String)>>,
        runtime: Arc<Runtime>,
        job_id: String,
        after_third: AfterThird,
    }

    impl ProgressSink for Recorder {
        fn report(&self, progress: f64, message: String) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                let count = {
                    let mut reports = self.reports.lock().unwrap();
                    reports.push((progress, message));
                    reports.len()
                };
                if count != 3 {
                    return;
                }
                match self.after_third {
                    AfterThird::Nothing => {}
                    AfterThird::FinishJob => {
                        // A store write sends no signal, so only the next heartbeat can see it.
                        self.runtime
                            .database
                            .finish_job(&self.job_id, "succeeded", FinishJob::default())
                            .await
                            .unwrap();
                    }
                    AfterThird::DeleteJob => {
                        let job_id = self.job_id.clone();
                        self.runtime
                            .database
                            .write(move |tx| tx.execute("DELETE FROM jobs WHERE id=?1", [job_id]))
                            .await
                            .unwrap();
                    }
                }
            })
        }
    }

    async fn heartbeat_wait(
        heartbeat: Duration,
        timeout_s: u64,
        after_third: AfterThird,
    ) -> (ToolResult, Vec<(f64, String)>) {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let job_id = harness.submit("work").await;
        let recorder = Arc::new(Recorder {
            reports: Mutex::new(Vec::new()),
            runtime: harness.runtime.clone(),
            job_id: job_id.clone(),
            after_third,
        });
        let mut ctx = context(&harness);
        ctx.progress = Some(recorder.clone());
        ctx.heartbeat = heartbeat;
        let arguments = args(json!({"job_ids": [job_id], "timeout_s": timeout_s}));
        let result = tokio::time::timeout(Duration::from_secs(20), wait(ctx, arguments))
            .await
            .expect("the wait did not end");
        let reports = recorder.reports.lock().unwrap().clone();
        (result, reports)
    }

    #[test]
    fn a_wait_lasts_an_hour_and_beats_every_thirty_seconds() {
        assert_eq!(MCP_WAIT_TIMEOUT_S, 3600);
        assert_eq!(MCP_HEARTBEAT_INTERVAL_S, 30.0);
    }

    #[tokio::test]
    async fn a_wait_reports_each_heartbeat_until_the_job_is_terminal() {
        let (result, reports) =
            heartbeat_wait(Duration::from_millis(20), 3600, AfterThird::FinishJob).await;
        assert_eq!(parsed(result)["job"]["state"], "succeeded");
        let queued = r#"{"state":"queued"}"#.to_owned();
        assert_eq!(
            reports,
            [(0.0, queued.clone()), (1.0, queued.clone()), (2.0, queued)]
        );
    }

    #[tokio::test]
    async fn a_heartbeat_for_a_job_that_is_gone_fails_with_unknown_job() {
        let (result, reports) =
            heartbeat_wait(Duration::from_millis(20), 3600, AfterThird::DeleteJob).await;
        let error = result.unwrap_err().into_refract("req-1").to_json();
        let error: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(error["code"], "unknown_job");
        assert_eq!(error["message"], "Job does not exist.");
        assert_eq!(error["next_action"], LIST_JOB_ID_ACTION);
        assert_eq!(reports.len(), 3);
    }

    #[tokio::test]
    async fn a_zero_heartbeat_does_not_report_without_pause() {
        let (result, reports) = heartbeat_wait(Duration::ZERO, 1, AfterThird::Nothing).await;
        assert_eq!(parsed(result)["job"]["state"], "queued");
        assert_eq!(reports.len(), 1, "{reports:?}");
    }

    #[tokio::test]
    async fn a_failed_driver_diagnostic_is_cut_in_wait_and_whole_in_the_record() {
        let marker = format!(
            "provider-secret-model-backend-detail-{}",
            "private-diagnostic-".repeat(700)
        );
        let error = marker.clone();
        let drivers = ClosureDrivers::new(move |_| {
            let error = error.clone();
            Box::pin(async move {
                DriverResult::new(DriverOutcome::TargetFatal, "", "", error, "backend_failure")
            })
        });
        let harness = Harness::start(drivers).await;
        let job_id = harness.submit("fail safely").await;
        let arguments = args(json!({"job_ids": [job_id], "timeout_s": 10}));
        let text = wait(context(&harness), arguments).await.unwrap();
        let payload: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(payload["failure_kind"], "target_fatal");
        assert!(!text.contains(&marker));
        let shown = payload["error"].as_str().unwrap();
        assert_eq!(shown.chars().count(), 2000);
        assert!(shown.starts_with("provider-secret-model-backend-detail-"));
        assert!(shown.ends_with(ERROR_CUT_MARKER));
        assert!(envelope_bytes(&text, false, true) < MAX_RESPONSE_BYTES);
        let stored = harness.runtime.database.job(&job_id).await.unwrap();
        assert_eq!(stored.unwrap().result.error, marker);
        harness.runtime.shutdown().await;
    }

    /// The root ID of a `response_too_large` error of a write that happened.
    fn applied_id(result: ToolResult) -> String {
        let error = result.unwrap_err().into_refract("req-1").to_json();
        let error: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(error["code"], "response_too_large", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("was applied"), "{message}");
        let (_, id) = message.split_once("ID: ").unwrap();
        id.trim_end_matches('.').to_owned()
    }

    #[tokio::test]
    async fn an_oversized_write_response_names_the_applied_job() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let database = &harness.runtime.database;
        let long_session = json!({"path": repo(&harness), "agent": "worker", "prompt": "submit",
                                  "session": "s".repeat(10_000)});

        let submitted = applied_id(submit(context(&harness), args(long_session)).await);
        assert!(database.job(&submitted).await.unwrap().is_some());

        database
            .finish_job(&submitted, "failed", FinishJob::default())
            .await
            .unwrap();
        let retry = json!({"path": repo(&harness), "from_job": submitted});
        let retried = applied_id(submit(context(&harness), args(retry)).await);
        let job = database.job(&retried).await.unwrap().unwrap();
        assert_eq!(job.from_job, submitted);
        let source = database.job(&submitted).await.unwrap().unwrap();
        assert_eq!(source.state, JobState::Failed);

        let arguments = args(json!({"job_id": retried}));
        assert_eq!(
            applied_id(cancel(context(&harness), arguments).await),
            retried
        );
        let job = database.job(&retried).await.unwrap().unwrap();
        assert_eq!(job.state, JobState::Cancelled);
    }

    #[tokio::test]
    async fn wait_shows_the_steps_of_the_latest_attempt_and_a_copy_has_none() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let database = &harness.runtime.database;
        let job_id = harness.submit("retry me").await;
        database.start_job(&job_id).await.unwrap();
        let first = database
            .begin_attempt(&job_id, "primary", "initial", "", None, "")
            .await
            .unwrap()
            .unwrap();
        let steps = json!([{"title": "Step 1", "status": "done"},
                           {"title": "Step 2", "status": "in_progress"}]);
        database
            .update_attempt_steps(first, steps.clone())
            .await
            .unwrap();
        let waited = wait_now(&harness, &job_id).await;
        assert_eq!(waited["steps"], steps);
        assert!(!waited["job"].as_object().unwrap().contains_key("steps"));
        let detail = database.job_detail(&job_id).await.unwrap().unwrap();
        assert_eq!(detail["steps"], steps);

        let outcome = AttemptOutcome {
            failure_kind: Some("transient".to_owned()),
            replay_safe: true,
            duration_ms: Some(5),
            ..AttemptOutcome::default()
        };
        database
            .finish_attempt(first, "failed", outcome)
            .await
            .unwrap();
        let second = database
            .begin_attempt(&job_id, "primary", "retry", "", None, "")
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first, second);
        assert_eq!(wait_now(&harness, &job_id).await["steps"], Value::Null);
        let detail = database.job_detail(&job_id).await.unwrap().unwrap();
        assert_eq!(detail["steps"], Value::Null);
        let payload = listed(&harness).await;
        assert_eq!(row(&payload, "active", &job_id)["steps"], Value::Null);

        database.update_attempt_steps(second, steps).await.unwrap();
        database
            .finish_job(&job_id, "succeeded", FinishJob::default())
            .await
            .unwrap();
        let copy = harness
            .runtime
            .submit_from_job(&job_id, &harness.project.id, "primary", None, None)
            .await
            .unwrap();
        assert_eq!(wait_now(&harness, &copy.job_id).await["steps"], Value::Null);
    }

    #[tokio::test]
    async fn list_puts_a_steps_summary_on_active_rows_only() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let database = &harness.runtime.database;
        let with_steps = async |prompt: &str, steps: Value| {
            let job_id = harness.submit(prompt).await;
            database.start_job(&job_id).await.unwrap();
            let attempt = database
                .begin_attempt(&job_id, "primary", "initial", "", None, "")
                .await
                .unwrap()
                .unwrap();
            database.update_attempt_steps(attempt, steps).await.unwrap();
            job_id
        };
        let current = with_steps(
            "work 1",
            json!([{"title": "Read spec", "status": "done"},
                   {"title": "Skip lint", "status": "skipped"},
                   {"title": "Write code", "status": "in_progress"},
                   {"title": "Run tests", "status": "in_progress"},
                   {"title": "Old check", "status": "failed"}]),
        )
        .await;
        let no_current = with_steps(
            "work 2",
            json!([{"title": "First", "status": "done"},
                   {"title": "Second", "status": "done"},
                   {"title": "Third", "status": "pending"}]),
        )
        .await;
        let queued = harness.submit("work 3").await;
        let terminal = with_steps("work 4", json!([{"title": "Finished", "status": "done"}])).await;
        database
            .finish_job(&terminal, "succeeded", FinishJob::default())
            .await
            .unwrap();

        let payload = listed(&harness).await;

        assert_eq!(payload["active"].as_array().unwrap().len(), 3);
        assert_eq!(payload["recent"].as_array().unwrap().len(), 1);
        assert_eq!(
            row(&payload, "active", &current)["steps"],
            json!({"done": 1, "total": 5, "current": "Write code"})
        );
        assert_eq!(
            row(&payload, "active", &no_current)["steps"],
            json!({"done": 2, "total": 3, "current": null})
        );
        assert_eq!(row(&payload, "active", &queued)["steps"], Value::Null);
        assert!(!row(&payload, "recent", &terminal).contains_key("steps"));
    }
}

/// Helpers that the tests of the MCP modules share.
#[cfg(test)]
pub(crate) mod tests_support {
    use crate::models::{JobResult, JobState, JobView};

    pub(crate) fn job(id: &str) -> JobView {
        JobView {
            id: id.to_owned(),
            project_id: "project-1".to_owned(),
            agent: "advise".to_owned(),
            profile: "balanced".to_owned(),
            state: JobState::Running,
            session: "advise".to_owned(),
            target_id: "primary".to_owned(),
            from_job: String::new(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-01T00:00:01Z".to_owned(),
            result: JobResult::default(),
            reasoning: String::new(),
            board_id: None,
            phase: None,
        }
    }
}
