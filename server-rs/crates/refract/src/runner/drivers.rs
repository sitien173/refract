//! The adapter between a Refract target and the `refract-agent-cli`
//! library. It owns the permission flags, the instruction channel, the result mapping, and the stored event rows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use refract_agent_cli::DriverRegistry as LibraryRegistry;
use refract_agent_cli::driver::{EventSink, Launch, RunOptions};
use refract_agent_cli::events::Event;
use refract_agent_cli::platform::{ProcessHold, hold_process, process_path, which};
use refract_agent_cli::transport::{BoxFuture, CancelToken, SpawnCallback};
use refract_agent_cli::types::{Capabilities, Outcome, Request, RunResult, Usage};
use serde_json::{Map, Value, json};

use crate::config::TargetConfig;
use crate::config::load::validate_target_args;
use crate::logging_setup::{is_sensitive_key, redact_text};
use crate::models::{ApiError, ErrorCode};
use crate::runner::processes::kill_process_tree;
use crate::runner::tokens::TokenSnapshot;

/// Stored text fields are redacted, then capped at this many characters.
pub const STREAM_TEXT_CAP: usize = 20_000;

/// Windows limits one command line to 32,767 characters. The Codex instruction override must leave room for the rest.
pub const CODEX_INSTRUCTION_MAX_CHARS: usize = 28_000;

const REQUEST_FATAL_CODES: [&str; 2] = ["bad_cwd", "invalid_prompt"];

/// The flag that carries agent and rule text for each backend. Refract owns it when a job has instruction text.
fn instruction_flag(backend: &str) -> Option<&'static str> {
    match backend {
        "claude" => Some("--append-system-prompt-file"),
        "pi" => Some("--append-system-prompt"),
        "agy" => Some("--add-dir"),
        _ => None,
    }
}

/// The outcome of one driver run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverOutcome {
    Success,
    Retryable,
    TargetFatal,
    RequestFatal,
    Cancelled,
}

impl DriverOutcome {
    /// The Python name of the outcome.
    pub fn as_str(self) -> &'static str {
        match self {
            DriverOutcome::Success => "SUCCESS",
            DriverOutcome::Retryable => "RETRYABLE",
            DriverOutcome::TargetFatal => "TARGET_FATAL",
            DriverOutcome::RequestFatal => "REQUEST_FATAL",
            DriverOutcome::Cancelled => "CANCELLED",
        }
    }
}

/// The normalized result of one driver run.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverResult {
    pub outcome: DriverOutcome,
    pub session_id: String,
    pub text: String,
    pub error: String,
    pub error_code: String,
    pub model: Option<String>,
    pub tokens: TokenSnapshot,
    pub cost_usd: Option<f64>,
    pub num_turns: Option<i64>,
}

impl DriverResult {
    /// A result with unknown tokens, model, cost, and turns.
    pub fn new(
        outcome: DriverOutcome,
        session_id: impl Into<String>,
        text: impl Into<String>,
        error: impl Into<String>,
        error_code: impl Into<String>,
    ) -> Self {
        Self {
            outcome,
            session_id: session_id.into(),
            text: text.into(),
            error: error.into(),
            error_code: error_code.into(),
            model: None,
            tokens: TokenSnapshot::default(),
            cost_usd: None,
            num_turns: None,
        }
    }
}

/// The agent text does not fit on the backend command line, or its channel cannot be written.
#[derive(Debug)]
pub enum InstructionError {
    /// The escaped agent text is too long. The message is the Python message.
    TooLong(String),
    /// A file or folder of the instruction channel could not be written, or the backend has no channel.
    Io(std::io::Error),
}

impl std::fmt::Display for InstructionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstructionError::TooLong(message) => f.write_str(message),
            InstructionError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl From<std::io::Error> for InstructionError {
    fn from(error: std::io::Error) -> Self {
        InstructionError::Io(error)
    }
}

/// One attempt, as the caller asks for it. It holds the keyword arguments of Python `DriverRegistry.execute`.
#[derive(Debug, Clone, Default)]
pub struct AttemptRequest {
    pub prompt: String,
    pub cwd: PathBuf,
    /// The session to resume. Empty starts a new session.
    pub session_id: String,
    /// The run timeout in seconds. Zero means no timeout.
    pub timeout_s: u64,
    pub env: std::collections::BTreeMap<String, String>,
    /// The agent and rule text. Empty adds no instruction flag.
    pub instructions: String,
    /// The folder that holds the instruction files. Required when `instructions` is not empty.
    pub run_dir: Option<PathBuf>,
    /// A reasoning level that replaces the one of the target. Some("") clears it.
    pub reasoning: Option<String>,
}

impl AttemptRequest {
    /// A request with the prompt and the working folder. Every option is unset.
    pub fn new(prompt: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            prompt: prompt.into(),
            cwd: cwd.into(),
            ..Self::default()
        }
    }
}

/// A request that the adapter refuses before it starts a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rejection {
    pub outcome: DriverOutcome,
    pub error: String,
    pub error_code: String,
}

fn reject(outcome: DriverOutcome, error: impl Into<String>, code: &str) -> Rejection {
    Rejection {
        outcome,
        error: error.into(),
        error_code: code.to_owned(),
    }
}

/// Receives each stored event row of a run.
pub type EventHandler = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// The check that decides whether a backend streams structured events.
pub type Probe = Arc<dyn Fn(&str) -> BoxFuture<'static, Capabilities> + Send + Sync>;

/// The hooks of one run: cancel signal, event handler, and spawn callback.
#[derive(Default)]
pub struct ExecuteHooks {
    pub cancel: CancelToken,
    pub on_event: Option<EventHandler>,
    pub on_spawn: Option<SpawnCallback>,
}

/// The seam that the invocation layer uses. Tests give it a scripted implementation.
pub trait Drivers: Send + Sync {
    fn available(&self, target: &TargetConfig) -> bool;

    fn supports_structured_streaming<'a>(
        &'a self,
        target: &'a TargetConfig,
        cancel: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, bool>;

    fn execute<'a>(
        &'a self,
        target: &'a TargetConfig,
        request: AttemptRequest,
        hooks: ExecuteHooks,
    ) -> BoxFuture<'a, DriverResult>;
}

/// Return a value as a TOML basic string for a Codex `-c` override.
pub fn toml_string(value: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_default()
        .replace('\x7f', "\\u007f")
}

/// The Refract-owned flags that go before and after the target args.
pub fn owned_args(target: &TargetConfig, reasoning: Option<&str>) -> (Vec<String>, Vec<String>) {
    let strings = |values: &[&str]| values.iter().map(|value| value.to_string()).collect();
    match target.backend.as_str() {
        "claude" => (
            strings(&["--permission-mode", "bypassPermissions"]),
            Vec::new(),
        ),
        "agy" => (strings(&["--dangerously-skip-permissions"]), Vec::new()),
        // After the user args, so a target cannot disable the project approval that the daemon needs.
        "pi" => (Vec::new(), strings(&["--approve"])),
        "codex" => {
            let mut after: Vec<String> = Vec::new();
            if !target.backend_profile.is_empty() {
                after.extend(["--profile".to_owned(), target.backend_profile.clone()]);
            }
            if !target.model.is_empty() {
                after.extend(["--model".to_owned(), target.model.clone()]);
                if !target.backend_profile.is_empty() {
                    after.extend([
                        "-c".to_owned(),
                        format!("model={}", toml_string(&target.model)),
                    ]);
                }
            }
            let effective = reasoning.unwrap_or(&target.reasoning);
            if !effective.is_empty() {
                after.extend([
                    "-c".to_owned(),
                    format!("model_reasoning_effort={}", toml_string(effective)),
                ]);
            }
            (strings(&["--yolo"]), after)
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// Write the instruction text under `run_dir` as the backend needs it and return the argv that loads it.
pub fn instruction_args(
    backend: &str,
    text: &str,
    run_dir: &Path,
) -> Result<Vec<String>, InstructionError> {
    if backend == "codex" {
        let value = format!("developer_instructions={}", toml_string(text));
        let length = value.chars().count();
        if length > CODEX_INSTRUCTION_MAX_CHARS {
            return Err(InstructionError::TooLong(format!(
                "The agent text is {length} characters after TOML escaping; the Codex limit is {CODEX_INSTRUCTION_MAX_CHARS}. Shorten the agent or its rules."
            )));
        }
        return Ok(vec!["-c".to_owned(), value]);
    }
    let Some(flag) = instruction_flag(backend) else {
        return Err(InstructionError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("no instruction channel for backend {backend}"),
        )));
    };
    std::fs::create_dir_all(run_dir)?;
    if backend == "agy" {
        let folder = run_dir.join("agy");
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("AGENTS.md"), text)?;
        return Ok(vec![flag.to_owned(), folder.to_string_lossy().into_owned()]);
    }
    let path = run_dir.join("instructions.md");
    std::fs::write(&path, text)?;
    Ok(vec![flag.to_owned(), path.to_string_lossy().into_owned()])
}

/// True when target args already set the instruction channel that Refract owns.
fn instruction_conflict(target: &TargetConfig) -> bool {
    if target.backend == "codex" {
        return target
            .args
            .iter()
            .any(|value| value.starts_with("developer_instructions="));
    }
    match instruction_flag(&target.backend) {
        Some(flag) if flag != "--add-dir" => target
            .args
            .iter()
            .any(|value| value == flag || value.starts_with(&format!("{flag}="))),
        _ => false,
    }
}

/// Compile the target policy into the argv that Refract owns. Model, reasoning, and system prompt are request
/// fields, except for codex. A violation of the args rules is the error text.
pub fn target_args(target: &TargetConfig, reasoning: Option<&str>) -> Result<Vec<String>, String> {
    validate_target_args(&target.id, &target.backend, &target.args)?;
    let (before, after) = owned_args(target, reasoning);
    Ok(before
        .into_iter()
        .chain(target.args.iter().cloned())
        .chain(after)
        .collect())
}

fn tokens_of(usage: &Usage) -> TokenSnapshot {
    TokenSnapshot {
        context_used: usage.context_used,
        context_window: usage.context_window,
        input: usage.input,
        output: usage.output,
        cache_read: usage.cache_read,
        cache_write: usage.cache_write,
    }
}

fn outcome_of(result: &RunResult) -> DriverOutcome {
    let code = result
        .error
        .as_ref()
        .map_or("", |error| error.code.as_str());
    match result.outcome {
        Outcome::Success => DriverOutcome::Success,
        Outcome::Cancelled => DriverOutcome::Cancelled,
        Outcome::RequestFatal if REQUEST_FATAL_CODES.contains(&code) => DriverOutcome::RequestFatal,
        Outcome::RequestFatal if code == "context_overflow" => DriverOutcome::Retryable,
        Outcome::RequestFatal | Outcome::AgentFatal | Outcome::LimitReached => {
            DriverOutcome::TargetFatal
        }
        _ => DriverOutcome::Retryable,
    }
}

/// Map a library result to a driver result.
pub fn normalize(result: &RunResult) -> DriverResult {
    let failed = result.outcome != Outcome::Success;
    let diagnostic = result.error.as_ref().filter(|_| failed);
    DriverResult {
        outcome: outcome_of(result),
        session_id: result.session_id.clone().unwrap_or_default(),
        text: result.text.clone(),
        error: diagnostic.map_or_else(String::new, |error| error.message.clone()),
        error_code: diagnostic.map_or_else(String::new, |error| error.code.as_str().to_owned()),
        model: result.model.clone(),
        tokens: tokens_of(&result.usage),
        cost_usd: result.cost_usd,
        num_turns: result.num_turns,
    }
}

/// Redact then cap every string in a JSON value. Return the value and whether any string was capped.
///
/// Each string is sliced to twice the cap first, so redaction stays cheap on huge text. With `redact_keys`, a
/// value under a sensitive key is replaced whole. Lengths count characters, like Python.
pub fn redact_and_cap(value: &Value, redact_keys: bool) -> (Value, bool) {
    match value {
        Value::String(text) => {
            let head: String = text.chars().take(2 * STREAM_TEXT_CAP).collect();
            let oversized = text.chars().nth(2 * STREAM_TEXT_CAP).is_some();
            let redacted = redact_text(&head);
            let overflow = redacted.chars().nth(STREAM_TEXT_CAP).is_some();
            let capped: String = redacted.chars().take(STREAM_TEXT_CAP).collect();
            (Value::String(capped), oversized || overflow)
        }
        Value::Array(items) => {
            let mut any = false;
            let kept = items
                .iter()
                .map(|item| {
                    let (kept, capped) = redact_and_cap(item, redact_keys);
                    any |= capped;
                    kept
                })
                .collect();
            (Value::Array(kept), any)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            let mut any = false;
            for (key, item) in map {
                if redact_keys && is_sensitive_key(key) {
                    out.insert(key.clone(), Value::String("[REDACTED]".to_owned()));
                    continue;
                }
                let (kept, capped) = redact_and_cap(item, redact_keys);
                any |= capped;
                out.insert(key.clone(), kept);
            }
            (Value::Object(out), any)
        }
        other => (other.clone(), false),
    }
}

/// Convert a library event to the stored stream row, or None for an event that Refract does not store.
pub fn event_dict(event: &Event) -> Option<Value> {
    let mut data = Map::new();
    let mut truncated = false;
    let kind: &str = match event {
        Event::TextDelta { text, .. } | Event::ReasoningDelta { text, .. } => {
            data.insert("text".into(), json!(text));
            event.kind()
        }
        Event::MessageStarted { .. } | Event::MessageCompleted { .. } => event.kind(),
        Event::ToolStarted {
            tool,
            activity,
            input,
            ..
        } => {
            let (input, capped) = redact_and_cap(input, true);
            truncated = capped;
            data.insert("tool".into(), json!(tool));
            data.insert("activity".into(), json!(activity.as_str()));
            data.insert("input".into(), input);
            event.kind()
        }
        Event::ToolCompleted { status, output, .. } => {
            data.insert("status".into(), json!(status.as_str()));
            if !output.is_null() {
                let (output, capped) = redact_and_cap(output, false);
                truncated = capped;
                data.insert("output".into(), output);
            }
            event.kind()
        }
        Event::FileChanged { path, change, .. } => {
            let (path, capped) = redact_and_cap(&Value::String(path.clone()), false);
            truncated = capped;
            data.insert("path".into(), path);
            data.insert("change".into(), json!(change.as_str()));
            event.kind()
        }
        Event::Notice { code, message, .. } => {
            let level = if code == "error" || code == "warning" {
                code.as_str()
            } else {
                "info"
            };
            let (message, capped) = redact_and_cap(&Value::String(message.clone()), false);
            truncated = capped;
            data.insert("level".into(), json!(level));
            data.insert("message".into(), message);
            event.kind()
        }
        Event::UsageUpdated { usage, .. } => {
            if let Value::Object(map) = tokens_of(usage).to_json() {
                data = map;
            }
            "telemetry.updated"
        }
        _ => return None,
    };
    if truncated {
        data.insert("truncated".into(), Value::Bool(true));
    }
    let mut row = Map::new();
    row.insert("kind".into(), json!(kind));
    if let Some(entity_id) = event.entity_id() {
        row.insert("entity_id".into(), json!(entity_id));
    }
    row.insert("data".into(), Value::Object(data));
    Some(Value::Object(row))
}

/// Set `target` once `source` is set.
pub async fn mirror_cancel(source: &CancelToken, target: &CancelToken) {
    source.cancelled().await;
    target.cancel();
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

/// Build the library request, or the reason that the target or the call is invalid. The order of the checks
/// is the order of Python: target args, instruction channel, backend, request fields.
pub(crate) fn build_request(
    target: &TargetConfig,
    attempt: &AttemptRequest,
    registry: &LibraryRegistry,
) -> Result<Request, Rejection> {
    let effective = attempt
        .reasoning
        .clone()
        .unwrap_or_else(|| target.reasoning.clone());
    let known = registry.get(&target.backend).is_some();
    let mut args = target_args(target, Some(&effective))
        .map_err(|error| reject(DriverOutcome::TargetFatal, error, "invalid_args"))?;
    if !attempt.instructions.is_empty() {
        if instruction_conflict(target) {
            return Err(reject(
                DriverOutcome::TargetFatal,
                format!(
                    "Target {} args set the agent instruction channel that Refract owns",
                    refract_agent_cli::args::py_repr(&target.id)
                ),
                "invalid_args",
            ));
        }
        let Some(run_dir) = attempt.run_dir.as_deref() else {
            return Err(reject(
                DriverOutcome::TargetFatal,
                "Instruction text needs a run directory",
                "invalid_args",
            ));
        };
        if known {
            match instruction_args(&target.backend, &attempt.instructions, run_dir) {
                Ok(extra) => args.extend(extra),
                Err(InstructionError::TooLong(message)) => {
                    return Err(reject(
                        DriverOutcome::RequestFatal,
                        message,
                        "agent_invalid",
                    ));
                }
                Err(InstructionError::Io(error)) => {
                    return Err(reject(
                        DriverOutcome::TargetFatal,
                        format!("could not write the instruction text: {error}"),
                        "spawn_failed",
                    ));
                }
            }
        }
    }
    if !known {
        return Err(reject(
            DriverOutcome::TargetFatal,
            format!("Unsupported backend: {}", target.backend),
            "invalid_args",
        ));
    }
    let backend = target.backend.as_str();
    let mut request = Request::new(backend, attempt.prompt.clone(), attempt.cwd.clone());
    request.session_id = non_empty(&attempt.session_id);
    request.model = if backend == "codex" {
        None
    } else {
        non_empty(&target.model)
    };
    // Codex carries reasoning in args. Agy ignored the field before the library existed.
    request.reasoning = if backend == "codex" || backend == "agy" {
        None
    } else {
        non_empty(&effective)
    };
    request.system_prompt = if backend == "codex" || backend == "agy" {
        None
    } else {
        non_empty(&target.system_prompt)
    };
    request.args = args;
    request.env = attempt.env.clone();
    request.timeout_s = (attempt.timeout_s > 0).then_some(attempt.timeout_s as f64);
    Ok(request)
}

/// The launch of one attempt, as the backend CLI would run it: argv, stdin, and read-back files.
///
/// It runs no process and writes only the instruction files. The executable is the path that the search path
/// resolves, or the bare name of the executable when the CLI is not installed. The folder that agy uses for its
/// log file is not created.
pub fn build_launch(target: &TargetConfig, attempt: &AttemptRequest) -> Result<Launch, ApiError> {
    let library = LibraryRegistry::new();
    let request = build_request(target, attempt, &library)
        .map_err(|rejection| ApiError::new(ErrorCode::InvalidArgs, rejection.error))?;
    let driver = library.get(&request.driver).ok_or_else(|| {
        ApiError::new(
            ErrorCode::InvalidArgs,
            format!("Unsupported backend: {}", request.driver),
        )
    })?;
    let search_path = request
        .env
        .get("PATH")
        .cloned()
        .unwrap_or_else(process_path);
    let executable = which(driver.executable(), &search_path)
        .unwrap_or_else(|| PathBuf::from(driver.executable()));
    let tmp = std::env::temp_dir().join("refract-launch");
    driver
        .launch(&request, &executable, &tmp)
        .map_err(|error| ApiError::new(ErrorCode::InvalidArgs, error.message))
}

/// The driver registry of the runner: availability, capability probe, and execution.
pub struct DriverRegistry {
    library: LibraryRegistry,
    cache: Mutex<HashMap<String, bool>>,
    probe: Probe,
    search_path: Option<String>,
}

impl Default for DriverRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl DriverRegistry {
    /// A registry with the four built-in drivers, the library capability check, and the process search path.
    pub fn new() -> Self {
        let probe: Probe = Arc::new(|backend: &str| {
            let backend = backend.to_owned();
            Box::pin(async move { refract_agent_cli::api::check(&backend, None).await })
        });
        Self {
            library: LibraryRegistry::new(),
            cache: Mutex::new(HashMap::new()),
            probe,
            search_path: None,
        }
    }

    /// Look up executables on `path` instead of the search path of the process.
    #[must_use]
    pub fn with_search_path(mut self, path: impl Into<String>) -> Self {
        self.search_path = Some(path.into());
        self
    }

    /// Use `probe` for the capability check.
    #[must_use]
    pub fn with_probe(mut self, probe: Probe) -> Self {
        self.probe = probe;
        self
    }

    fn resolve(&self, backend: &str) -> Option<PathBuf> {
        let path = self.search_path.clone().unwrap_or_else(process_path);
        which(backend, &path)
    }

    /// True when the CLI of the target backend is on the search path.
    pub fn available(&self, target: &TargetConfig) -> bool {
        self.resolve(&target.backend).is_some()
    }

    /// Check whether the backend streams structured events. A known answer is cached for each executable path.
    /// A missing CLI, an unknown answer, and a cancel before the answer all read false.
    pub async fn supports_structured_streaming(
        &self,
        target: &TargetConfig,
        cancel: Option<&CancelToken>,
    ) -> bool {
        let Some(resolved) = self.resolve(&target.backend) else {
            return false;
        };
        let key = resolved.to_string_lossy().into_owned();
        if let Some(known) = self.cache.lock().unwrap().get(&key) {
            return *known;
        }
        let probe = (self.probe)(&target.backend);
        let capabilities = match cancel {
            Some(token) => {
                tokio::select! {
                    capabilities = probe => capabilities,
                    () = token.cancelled() => return false,
                }
            }
            None => probe.await,
        };
        match capabilities.structured_streaming {
            Some(supported) => {
                self.cache.lock().unwrap().insert(key, supported);
                supported
            }
            None => false,
        }
    }

    /// Run one attempt and return its normalized result.
    pub async fn execute(
        &self,
        target: &TargetConfig,
        attempt: AttemptRequest,
        hooks: ExecuteHooks,
    ) -> DriverResult {
        let request = match build_request(target, &attempt, &self.library) {
            Ok(request) => request,
            Err(rejection) => {
                return DriverResult::new(
                    rejection.outcome,
                    attempt.session_id.clone(),
                    "",
                    rejection.error,
                    rejection.error_code,
                );
            }
        };
        let ExecuteHooks {
            cancel,
            on_event,
            on_spawn,
        } = hooks;
        let library_cancel = CancelToken::new();
        let spawned_pid = Arc::new(SpawnedWorker::default());
        let killed_tree = Arc::new(AtomicBool::new(false));

        // Cancel kills the tree by parent and child first on Windows. MSIX pwsh.exe places children outside the
        // Job Object that the library ends on cancel.
        let watcher = tokio::spawn({
            let (cancel, library_cancel) = (cancel.clone(), library_cancel.clone());
            let (spawned_pid, killed_tree) = (spawned_pid.clone(), killed_tree.clone());
            async move {
                cancel.cancelled().await;
                if cfg!(windows)
                    && spawned_pid.id() != 0
                    && !killed_tree.swap(true, Ordering::SeqCst)
                {
                    // The closure owns the hold until the kill ends, also when this task is aborted.
                    let _ =
                        tokio::task::spawn_blocking(move || kill_process_tree(spawned_pid.id()))
                            .await;
                }
                library_cancel.cancel();
            }
        });
        let on_spawn: SpawnCallback = {
            let (spawned_pid, killed_tree, cancel) =
                (spawned_pid.clone(), killed_tree.clone(), cancel.clone());
            Box::new(move |pid| {
                spawned_pid.record(pid);
                Box::pin(async move {
                    if cfg!(windows)
                        && spawned_pid.id() != 0
                        && cancel.is_cancelled()
                        && !killed_tree.swap(true, Ordering::SeqCst)
                    {
                        let _ = tokio::task::spawn_blocking(move || {
                            kill_process_tree(spawned_pid.id());
                        })
                        .await;
                    }
                    if let Some(on_spawn) = on_spawn {
                        on_spawn(pid).await;
                    }
                })
            })
        };
        let sink: EventSink = Box::new(move |event: Event| {
            let handler = on_event.clone();
            Box::pin(async move {
                if let (Some(row), Some(handler)) = (event_dict(&event), handler) {
                    handler(row).await;
                }
            })
        });
        let options = RunOptions {
            on_event: Some(sink),
            cancel: Some(library_cancel),
            on_spawn: Some(on_spawn),
        };
        let outcome = refract_agent_cli::api::run_with(request, options, Some(&self.library)).await;
        watcher.abort();
        let normalized = match outcome {
            Ok(result) => normalize(&result),
            Err(error) => DriverResult::new(
                DriverOutcome::TargetFatal,
                attempt.session_id.clone(),
                "",
                error.message,
                error.code.as_str(),
            ),
        };
        let cancelled_by_kill = killed_tree.load(Ordering::SeqCst)
            && !matches!(
                normalized.outcome,
                DriverOutcome::Cancelled | DriverOutcome::Success
            );
        if cancelled_by_kill {
            return DriverResult {
                outcome: DriverOutcome::Cancelled,
                error: "run cancelled".to_owned(),
                error_code: "cancelled".to_owned(),
                ..normalized
            };
        }
        normalized
    }
}

/// The worker process that a cancel kills. It holds the process ID, so that the ID cannot name an unrelated
/// process after the worker exits.
#[derive(Default)]
struct SpawnedWorker(OnceLock<ProcessHold>);

impl SpawnedWorker {
    /// Call this while the run still keeps the worker process, in the first part of its spawn callback.
    fn record(&self, pid: u32) {
        if let Some(hold) = hold_process(pid) {
            let _ = self.0.set(hold);
        }
    }

    /// The held process ID, or 0 before the spawn and when Windows could not open the process.
    fn id(&self) -> u32 {
        self.0.get().map_or(0, ProcessHold::id)
    }
}

impl Drivers for DriverRegistry {
    fn available(&self, target: &TargetConfig) -> bool {
        DriverRegistry::available(self, target)
    }

    fn supports_structured_streaming<'a>(
        &'a self,
        target: &'a TargetConfig,
        cancel: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(DriverRegistry::supports_structured_streaming(
            self, target, cancel,
        ))
    }

    fn execute<'a>(
        &'a self,
        target: &'a TargetConfig,
        request: AttemptRequest,
        hooks: ExecuteHooks,
    ) -> BoxFuture<'a, DriverResult> {
        Box::pin(DriverRegistry::execute(self, target, request, hooks))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use refract_agent_cli::events::{Activity, Evidence, FileChange, ToolStatus};
    use refract_agent_cli::types::{Diagnostic, ErrorCode as LibCode, Outcome, RunResult, Usage};
    use serde_json::{Value, json};

    use super::*;
    use crate::runner::test_support::stub_cli;

    #[cfg(windows)]
    #[test]
    fn a_recorded_worker_keeps_its_pid_from_reuse_after_it_exits() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "exit"])
            .spawn()
            .unwrap();
        let worker = SpawnedWorker::default();
        worker.record(child.id());
        child.wait().unwrap();
        drop(child);

        // The process object, and so its ID, lives only while a handle is open.
        assert!(
            refract_agent_cli::platform::hold_process(worker.id()).is_some(),
            "Windows can give the worker ID to another process"
        );
    }

    fn secret() -> String {
        format!("sk-ant-api03-{}", "A".repeat(40))
    }

    fn target(backend: &str) -> TargetConfig {
        TargetConfig::new("t", backend)
    }

    fn target_with(backend: &str, set: impl FnOnce(&mut TargetConfig)) -> TargetConfig {
        let mut target = target(backend);
        set(&mut target);
        target
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn tokens(pairs: &[(&str, i64)]) -> TokenSnapshot {
        let mut snapshot = TokenSnapshot::default();
        for (key, value) in pairs {
            let slot = match *key {
                "context_used" => &mut snapshot.context_used,
                "context_window" => &mut snapshot.context_window,
                "input" => &mut snapshot.input,
                "output" => &mut snapshot.output,
                "cache_read" => &mut snapshot.cache_read,
                "cache_write" => &mut snapshot.cache_write,
                other => panic!("unknown token key {other}"),
            };
            *slot = Some(*value);
        }
        snapshot
    }

    // normalize

    #[test]
    fn normalize_preserves_usage_as_tokens() {
        let mut result = RunResult::new(Outcome::Success);
        result.session_id = Some("session".into());
        result.text = "done".into();
        result.usage = Usage {
            input: Some(17),
            context_window: Some(200),
            ..Usage::default()
        };

        let mut expected = DriverResult::new(DriverOutcome::Success, "session", "done", "", "");
        expected.tokens = tokens(&[("input", 17), ("context_window", 200)]);
        assert_eq!(normalize(&result), expected);
    }

    #[test]
    fn normalize_carries_cost_and_turns_and_defaults_them_to_none() {
        let mut reported = RunResult::new(Outcome::Success);
        reported.cost_usd = Some(0.25);
        reported.num_turns = Some(7);
        let reported = normalize(&reported);
        let absent = normalize(&RunResult::new(Outcome::Success));

        assert_eq!(
            (reported.cost_usd, reported.num_turns),
            (Some(0.25), Some(7))
        );
        assert_eq!((absent.cost_usd, absent.num_turns), (None, None));
    }

    #[test]
    fn a_driver_result_tokens_default_to_all_unknown() {
        let result = DriverResult::new(DriverOutcome::Success, "", "", "", "");
        assert_eq!(result.tokens, TokenSnapshot::default());
        assert_eq!(result.model, None);
    }

    fn failed(outcome: Outcome, code: LibCode) -> RunResult {
        let mut result = RunResult::new(outcome);
        result.error = Some(Diagnostic::new(code, format!("{} message", code.as_str())));
        result
    }

    #[test]
    fn normalize_outcome_table() {
        use DriverOutcome::{Cancelled, RequestFatal, Retryable, TargetFatal};
        let cases = [
            (Outcome::Cancelled, LibCode::Cancelled, Cancelled),
            (Outcome::RequestFatal, LibCode::BadCwd, RequestFatal),
            (Outcome::RequestFatal, LibCode::InvalidPrompt, RequestFatal),
            (Outcome::RequestFatal, LibCode::InvalidArgs, TargetFatal),
            (
                Outcome::RequestFatal,
                LibCode::UnsupportedOption,
                TargetFatal,
            ),
            (Outcome::RequestFatal, LibCode::InvalidModel, TargetFatal),
            (Outcome::RequestFatal, LibCode::ContextOverflow, Retryable),
            (Outcome::AgentFatal, LibCode::MissingCli, TargetFatal),
            (Outcome::AgentFatal, LibCode::SpawnFailed, TargetFatal),
            (Outcome::AgentFatal, LibCode::Auth, TargetFatal),
            (Outcome::AgentFatal, LibCode::ExecutionError, TargetFatal),
            (Outcome::LimitReached, LibCode::MaxTurns, TargetFatal),
            (Outcome::LimitReached, LibCode::Budget, TargetFatal),
            (Outcome::Retryable, LibCode::Timeout, Retryable),
            (Outcome::Retryable, LibCode::NoOutput, Retryable),
            (Outcome::Retryable, LibCode::ExecutionError, Retryable),
        ];
        for (library_outcome, code, expected) in cases {
            let result = normalize(&failed(library_outcome, code));
            assert_eq!(
                (
                    result.outcome,
                    result.error_code.as_str(),
                    result.error.clone()
                ),
                (
                    expected,
                    code.as_str(),
                    format!("{} message", code.as_str())
                ),
                "{library_outcome:?} {code:?}"
            );
        }
    }

    #[test]
    fn normalize_success_has_no_error_fields() {
        let mut library = RunResult::new(Outcome::Success);
        library.text = "ok".into();
        let result = normalize(&library);
        assert_eq!(
            (
                result.outcome,
                result.error_code.as_str(),
                result.error.as_str(),
                result.session_id.as_str()
            ),
            (DriverOutcome::Success, "", "", "")
        );
    }

    #[test]
    fn normalize_success_ignores_warnings() {
        let mut library = RunResult::new(Outcome::Success);
        library.warnings = vec![Diagnostic::new(LibCode::NoOutput, "w")];
        let result = normalize(&library);
        assert_eq!(
            (
                result.outcome,
                result.error_code.as_str(),
                result.error.as_str()
            ),
            (DriverOutcome::Success, "", "")
        );
    }

    #[test]
    fn normalize_failure_without_a_diagnostic_still_fails() {
        let result = normalize(&RunResult::new(Outcome::AgentFatal));
        assert_eq!(
            (
                result.outcome,
                result.error_code.as_str(),
                result.error.as_str()
            ),
            (DriverOutcome::TargetFatal, "", "")
        );
    }

    #[test]
    fn driver_outcomes_have_the_python_names() {
        let names: Vec<&str> = [
            DriverOutcome::Success,
            DriverOutcome::Retryable,
            DriverOutcome::TargetFatal,
            DriverOutcome::RequestFatal,
            DriverOutcome::Cancelled,
        ]
        .iter()
        .map(|outcome| outcome.as_str())
        .collect();
        assert_eq!(
            names,
            [
                "SUCCESS",
                "RETRYABLE",
                "TARGET_FATAL",
                "REQUEST_FATAL",
                "CANCELLED"
            ]
        );
    }

    // event_dict

    fn row(event: Event) -> Option<Value> {
        event_dict(&event)
    }

    #[test]
    fn event_dict_matches_the_stored_schema() {
        let cases: Vec<(Event, Option<Value>)> = vec![
            (
                Event::text_delta("hi", Some("msg-1".into())),
                Some(
                    json!({"kind": "assistant.text.delta", "entity_id": "msg-1", "data": {"text": "hi"}}),
                ),
            ),
            (
                Event::text_delta("hi", None),
                Some(json!({"kind": "assistant.text.delta", "data": {"text": "hi"}})),
            ),
            (
                Event::message_started(Some("msg-1".into())),
                Some(
                    json!({"kind": "assistant.message.started", "entity_id": "msg-1", "data": {}}),
                ),
            ),
            (
                Event::message_completed(Some("msg-1".into())),
                Some(
                    json!({"kind": "assistant.message.completed", "entity_id": "msg-1", "data": {}}),
                ),
            ),
            (
                Event::tool_started(
                    "Read",
                    Activity::ToolCall,
                    json!({"p": 1}),
                    Some("tool-1".into()),
                ),
                Some(json!({"kind": "tool.started", "entity_id": "tool-1",
                    "data": {"tool": "Read", "activity": "tool_call", "input": {"p": 1}}})),
            ),
            (
                Event::tool_completed(
                    "Read",
                    ToolStatus::Error,
                    Value::Null,
                    Some("tool-1".into()),
                ),
                Some(
                    json!({"kind": "tool.completed", "entity_id": "tool-1", "data": {"status": "error"}}),
                ),
            ),
            (
                Event::usage_updated(Usage {
                    input: Some(3),
                    output: Some(4),
                    ..Usage::default()
                }),
                Some(json!({"kind": "telemetry.updated",
                    "data": tokens(&[("input", 3), ("output", 4)]).to_json()})),
            ),
            (Event::session_identified("s"), None),
            (
                Event::run_completed(RunResult::new(Outcome::Success), 1),
                None,
            ),
            (
                Event::raw(
                    refract_agent_cli::events::Stream::Stdout,
                    serde_json::Map::new(),
                ),
                None,
            ),
            (
                Event::reasoning_delta("hmm", Some("msg-1".into())),
                Some(
                    json!({"kind": "assistant.reasoning.delta", "entity_id": "msg-1", "data": {"text": "hmm"}}),
                ),
            ),
            (
                Event::file_changed(
                    "src/a.py",
                    FileChange::Modified,
                    Evidence::Reported,
                    Some("f1".into()),
                ),
                Some(json!({"kind": "file.changed", "entity_id": "f1",
                    "data": {"path": "src/a.py", "change": "modified"}})),
            ),
            (
                Event::notice("error", "boom", None),
                Some(json!({"kind": "notice", "data": {"level": "error", "message": "boom"}})),
            ),
            (
                Event::notice("rate_limit", "slow", None),
                Some(json!({"kind": "notice", "data": {"level": "info", "message": "slow"}})),
            ),
            (
                Event::notice("warning", "careful", None),
                Some(json!({"kind": "notice", "data": {"level": "warning", "message": "careful"}})),
            ),
            (
                Event::tool_completed(
                    "Bash",
                    ToolStatus::Completed,
                    json!("ok"),
                    Some("t1".into()),
                ),
                Some(json!({"kind": "tool.completed", "entity_id": "t1",
                    "data": {"status": "completed", "output": "ok"}})),
            ),
        ];
        for (event, expected) in cases {
            assert_eq!(event_dict(&event), expected, "{event:?}");
        }
    }

    #[test]
    fn an_event_row_keeps_kind_then_entity_then_data() {
        let row = row(Event::text_delta("hi", Some("m".into()))).unwrap();
        let keys: Vec<&String> = row.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["kind", "entity_id", "data"]);
    }

    #[test]
    fn event_dict_caps_tool_output_at_20000_characters() {
        let row = row(Event::tool_completed(
            "Bash",
            ToolStatus::Completed,
            json!("x".repeat(50_000)),
            None,
        ))
        .unwrap();
        assert_eq!(row["data"]["output"], json!("x".repeat(20_000)));
        assert_eq!(row["data"]["truncated"], json!(true));
    }

    #[test]
    fn event_dict_caps_nested_output_strings_and_leaves_short_output_untouched() {
        let output = json!({"a": ["y".repeat(30_000), 3], "b": "ok"});
        let capped = row(Event::tool_completed(
            "t",
            ToolStatus::Completed,
            output,
            None,
        ))
        .unwrap();
        assert_eq!(
            capped["data"]["output"],
            json!({"a": ["y".repeat(20_000), 3], "b": "ok"})
        );
        assert_eq!(capped["data"]["truncated"], json!(true));
        let short = row(Event::tool_completed(
            "t",
            ToolStatus::Completed,
            json!({"b": "ok"}),
            None,
        ))
        .unwrap();
        assert!(short["data"].get("truncated").is_none());
    }

    #[test]
    fn event_dict_redacts_nested_tool_input_and_output() {
        let secret = secret();
        let started = row(Event::tool_started(
            "Bash",
            Activity::Command,
            json!({"cmd": ["echo", {"k": secret}]}),
            None,
        ))
        .unwrap();
        let completed = row(Event::tool_completed(
            "Bash",
            ToolStatus::Completed,
            json!(format!("key {secret}")),
            None,
        ))
        .unwrap();

        assert!(!started.to_string().contains(&secret));
        assert!(!completed.to_string().contains(&secret));
        assert!(started.to_string().contains("[REDACTED]"));
        assert!(
            completed["data"]["output"]
                .as_str()
                .unwrap()
                .contains("[REDACTED]")
        );
    }

    #[test]
    fn event_dict_caps_tool_input_strings_and_flags_truncation() {
        let row = row(Event::tool_started(
            "Write",
            Activity::ToolCall,
            json!({"content": "z".repeat(25_000), "n": 1}),
            None,
        ))
        .unwrap();
        assert_eq!(
            row["data"]["input"],
            json!({"content": "z".repeat(20_000), "n": 1})
        );
        assert_eq!(row["data"]["truncated"], json!(true));
    }

    #[test]
    fn event_dict_redacts_before_capping() {
        let output = format!("{} {}", "x".repeat(19_989), secret());
        let row = row(Event::tool_completed(
            "t",
            ToolStatus::Completed,
            json!(output),
            None,
        ))
        .unwrap();
        let text = row["data"]["output"].as_str().unwrap();
        assert!(!text.contains("sk-ant"));
        assert_eq!(text, format!("{} [REDACTED]", "x".repeat(19_989)));
        assert!(row["data"].get("truncated").is_none());
    }

    #[test]
    fn event_dict_redacts_a_file_path_and_a_notice_message() {
        let secret = secret();
        let notice = row(Event::notice("error", secret.clone(), None)).unwrap();
        let changed = row(Event::file_changed(
            secret.clone(),
            FileChange::Added,
            Evidence::Reported,
            None,
        ))
        .unwrap();
        assert!(!notice.to_string().contains(&secret));
        assert!(!changed.to_string().contains(&secret));
    }

    #[test]
    fn redact_and_cap_handles_huge_text_and_redacts_a_secret_straddling_the_cap() {
        let (text, capped) = redact_and_cap(&json!("z".repeat(10_000_000)), false);
        assert_eq!(
            (text.as_str().unwrap().chars().count(), capped),
            (20_000, true)
        );

        let input = format!("{} {} tail", "x".repeat(19_990), secret());
        let (text, capped) = redact_and_cap(&json!(input), false);
        let text = text.as_str().unwrap().to_string();
        assert!(capped);
        assert!(
            text.starts_with(&format!("{} [REDACTE", "x".repeat(19_990))),
            "{text}"
        );
        assert!(!text.contains("AAAA") && !text.contains("sk-"));
    }

    #[test]
    fn the_cap_boundary_is_exact() {
        for (size, truncated) in [(20_000, false), (20_001, true)] {
            let row = row(Event::tool_completed(
                "t",
                ToolStatus::Completed,
                json!("x".repeat(size)),
                None,
            ))
            .unwrap();
            assert_eq!(
                row["data"]["output"].as_str().unwrap().chars().count(),
                20_000
            );
            assert_eq!(row["data"].get("truncated").is_some(), truncated, "{size}");
        }
    }

    #[test]
    fn the_cap_counts_characters_not_bytes() {
        let text = "\u{e9}".repeat(20_000);
        let (kept, capped) = redact_and_cap(&json!(text), false);
        assert_eq!(
            (kept.as_str().unwrap().chars().count(), capped),
            (20_000, false)
        );
    }

    #[test]
    fn tool_input_values_under_sensitive_keys_are_redacted() {
        let input = json!({
            "password": "hunter2",
            "authorization": "Basic dXNlcjpwYXNz",
            "env": {"GITHUB_TOKEN": "ghp_abcdefghijklmnop", "PATH": "/bin"},
            "calls": [{"api_key": "k"}],
            "command": "ls",
        });
        let row = row(Event::tool_started("Bash", Activity::Command, input, None)).unwrap();
        assert_eq!(
            row["data"]["input"],
            json!({
                "password": "[REDACTED]",
                "authorization": "[REDACTED]",
                "env": {"GITHUB_TOKEN": "[REDACTED]", "PATH": "/bin"},
                "calls": [{"api_key": "[REDACTED]"}],
                "command": "ls",
            })
        );
        assert!(row["data"].get("truncated").is_none());
    }

    #[test]
    fn a_notice_message_and_a_file_path_are_capped() {
        let notice = row(Event::notice("error", "m".repeat(25_000), None)).unwrap();
        let changed = row(Event::file_changed(
            "p".repeat(25_000),
            FileChange::Added,
            Evidence::Reported,
            None,
        ))
        .unwrap();
        assert_eq!(
            notice["data"]["message"].as_str().unwrap().chars().count(),
            20_000
        );
        assert_eq!(notice["data"]["truncated"], json!(true));
        assert_eq!(
            changed["data"]["path"].as_str().unwrap().chars().count(),
            20_000
        );
        assert_eq!(changed["data"]["truncated"], json!(true));
    }

    // toml_string and the instruction channel

    #[test]
    fn toml_string_escapes_like_json_and_escapes_delete() {
        assert_eq!(toml_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(toml_string("a\x7fb"), "\"a\\u007fb\"");
        assert_eq!(toml_string("ünï"), "\"ünï\"");
    }

    const TEXT: &str =
        "Agent body.\n\n## Rule: testing\n\nRun the tests. Use \"quotes\" and ünïcode.";

    #[test]
    fn file_channels_write_the_text_under_the_run_dir() {
        for (backend, flag, relative) in [
            ("claude", "--append-system-prompt-file", "instructions.md"),
            ("pi", "--append-system-prompt", "instructions.md"),
            ("agy", "--add-dir", "agy/AGENTS.md"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let run_dir = dir.path().join("runs").join("job").join("1");
            let args = instruction_args(backend, TEXT, &run_dir).unwrap();
            assert_eq!(args[0], flag, "{backend}");
            assert_eq!(
                std::fs::read_to_string(run_dir.join(relative)).unwrap(),
                TEXT,
                "{backend}"
            );
            let expected = if backend == "agy" {
                run_dir.join("agy")
            } else {
                run_dir.join(relative)
            };
            assert_eq!(PathBuf::from(&args[1]), expected, "{backend}");
        }
    }

    #[test]
    fn the_codex_channel_is_a_quoted_config_override_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("run");
        assert_eq!(
            instruction_args("codex", TEXT, &run_dir).unwrap(),
            [
                "-c".to_string(),
                format!("developer_instructions={}", toml_string(TEXT))
            ]
        );
        assert!(!run_dir.exists());
    }

    #[test]
    fn codex_text_too_long_for_the_command_line_is_request_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let text = "\\".repeat(20_000);
        let error = instruction_args("codex", &text, &dir.path().join("run")).unwrap_err();
        assert!(matches!(error, InstructionError::TooLong(_)));

        let mut attempt = AttemptRequest::new("p", dir.path());
        attempt.instructions = text;
        attempt.run_dir = Some(dir.path().join("run"));
        let rejection =
            build_request(&target("codex"), &attempt, &LibraryRegistry::new()).unwrap_err();
        assert_eq!(
            (rejection.outcome, rejection.error_code.as_str()),
            (DriverOutcome::RequestFatal, "agent_invalid")
        );
        assert!(rejection.error.contains("28000"), "{}", rejection.error);
        assert!(
            rejection.error.starts_with("The agent text is 40"),
            "{}",
            rejection.error
        );
    }

    fn with_instructions(dir: &Path, session_id: &str) -> AttemptRequest {
        let mut attempt = AttemptRequest::new("p", dir);
        attempt.session_id = session_id.to_string();
        attempt.instructions = TEXT.to_string();
        attempt.run_dir = Some(dir.join("run"));
        attempt
    }

    #[test]
    fn fresh_and_resumed_runs_pass_the_same_instruction_flags() {
        let dir = tempfile::tempdir().unwrap();
        for backend in ["claude", "codex", "pi", "agy"] {
            let target = target(backend);
            let registry = LibraryRegistry::new();
            let fresh =
                build_request(&target, &with_instructions(dir.path(), ""), &registry).unwrap();
            let resumed =
                build_request(&target, &with_instructions(dir.path(), "s"), &registry).unwrap();
            assert_eq!(fresh.args, resumed.args, "{backend}");
            let flag = instruction_args(backend, TEXT, &dir.path().join("run")).unwrap()[0].clone();
            assert!(fresh.args.contains(&flag), "{backend}");
        }
    }

    #[test]
    fn a_target_that_sets_the_owned_flag_is_invalid_args() {
        let dir = tempfile::tempdir().unwrap();
        let registry = LibraryRegistry::new();
        for (backend, args) in [
            ("claude", strings(&["--append-system-prompt-file", "x"])),
            ("claude", strings(&["--append-system-prompt-file=x"])),
            ("pi", strings(&["--append-system-prompt", "x"])),
            ("codex", strings(&["-c", "developer_instructions='x'"])),
        ] {
            let target = target_with(backend, |target| target.args = args.clone());
            let rejection =
                build_request(&target, &with_instructions(dir.path(), ""), &registry).unwrap_err();
            assert_eq!(
                (rejection.outcome, rejection.error_code.as_str()),
                (DriverOutcome::TargetFatal, "invalid_args"),
                "{backend} {args:?}"
            );
        }
        assert!(!dir.path().join("run").exists());
    }

    #[test]
    fn instruction_text_without_a_run_dir_is_invalid_args() {
        let mut attempt = AttemptRequest::new("p", ".");
        attempt.instructions = TEXT.to_string();
        let rejection =
            build_request(&target("claude"), &attempt, &LibraryRegistry::new()).unwrap_err();
        assert_eq!(
            (
                rejection.outcome,
                rejection.error_code.as_str(),
                rejection.error.as_str()
            ),
            (
                DriverOutcome::TargetFatal,
                "invalid_args",
                "Instruction text needs a run directory"
            )
        );
    }

    #[test]
    fn no_instruction_text_adds_no_flag() {
        let request = build_request(
            &target("claude"),
            &AttemptRequest::new("p", "."),
            &LibraryRegistry::new(),
        )
        .unwrap();
        assert!(
            !request
                .args
                .iter()
                .any(|arg| arg == "--append-system-prompt-file")
        );
    }

    // target_args

    #[test]
    fn target_args_characterization() {
        type Case = (
            &'static str,
            TargetConfig,
            Result<Vec<&'static str>, &'static str>,
        );
        let full = |backend: &str| {
            target_with(backend, |t| {
                t.model = "m".into();
                t.reasoning = "r".into();
                t.system_prompt = "s".into();
                t.backend_profile = "bp".into();
                t.args = strings(&["--x"]);
            })
        };
        let cases: Vec<Case> = vec![
            (
                "agy_plain",
                target("agy"),
                Ok(vec!["--dangerously-skip-permissions"]),
            ),
            (
                "agy_ignores_policy_fields",
                full("agy"),
                Ok(vec!["--dangerously-skip-permissions", "--x"]),
            ),
            ("codex_plain", target("codex"), Ok(vec!["--yolo"])),
            (
                "codex_profile",
                target_with("codex", |t| t.backend_profile = "bp".into()),
                Ok(vec!["--yolo", "--profile", "bp"]),
            ),
            (
                "codex_model_follows_target_args",
                target_with("codex", |t| t.model = "m".into()),
                Ok(vec!["--yolo", "--model", "m"]),
            ),
            (
                "codex_profile_model",
                target_with("codex", |t| {
                    t.model = "m".into();
                    t.backend_profile = "bp".into();
                }),
                Ok(vec![
                    "--yolo",
                    "--profile",
                    "bp",
                    "--model",
                    "m",
                    "-c",
                    "model=\"m\"",
                ]),
            ),
            (
                "codex_profile_model_escaped",
                target_with("codex", |t| {
                    t.model = "a\\b\"c".into();
                    t.backend_profile = "bp".into();
                }),
                Ok(vec![
                    "--yolo",
                    "--profile",
                    "bp",
                    "--model",
                    "a\\b\"c",
                    "-c",
                    "model=\"a\\\\b\\\"c\"",
                ]),
            ),
            (
                "codex_reasoning_follows_target_args",
                target_with("codex", |t| t.reasoning = "high".into()),
                Ok(vec!["--yolo", "-c", "model_reasoning_effort=\"high\""]),
            ),
            (
                "codex_all",
                target_with("codex", |t| {
                    t.model = "m".into();
                    t.reasoning = "r".into();
                    t.system_prompt = "s".into();
                    t.backend_profile = "bp".into();
                    t.args = strings(&["--x", "y"]);
                }),
                Ok(vec![
                    "--yolo",
                    "--x",
                    "y",
                    "--profile",
                    "bp",
                    "--model",
                    "m",
                    "-c",
                    "model=\"m\"",
                    "-c",
                    "model_reasoning_effort=\"r\"",
                ]),
            ),
            (
                "codex_profile_model_reasoning",
                target_with("codex", |t| {
                    t.model = "m".into();
                    t.reasoning = "high".into();
                    t.backend_profile = "bp".into();
                }),
                Ok(vec![
                    "--yolo",
                    "--profile",
                    "bp",
                    "--model",
                    "m",
                    "-c",
                    "model=\"m\"",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                ]),
            ),
            (
                "codex_profile_reasoning_without_model",
                target_with("codex", |t| {
                    t.reasoning = "high".into();
                    t.backend_profile = "bp".into();
                }),
                Ok(vec![
                    "--yolo",
                    "--profile",
                    "bp",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                ]),
            ),
            ("pi_plain", target("pi"), Ok(vec!["--approve"])),
            (
                "pi_user_args_then_approve",
                target_with("pi", |t| t.args = strings(&["--x"])),
                Ok(vec!["--x", "--approve"]),
            ),
            ("pi_all", full("pi"), Ok(vec!["--x", "--approve"])),
            (
                "claude_plain",
                target("claude"),
                Ok(vec!["--permission-mode", "bypassPermissions"]),
            ),
            (
                "claude_all",
                full("claude"),
                Ok(vec!["--permission-mode", "bypassPermissions", "--x"]),
            ),
            (
                "unknown_backend_passthrough",
                target_with("other", |t| {
                    t.model = "m".into();
                    t.reasoning = "r".into();
                    t.args = strings(&["--x"]);
                }),
                Ok(vec!["--x"]),
            ),
            (
                "user_args_keep_order",
                target_with("claude", |t| {
                    t.model = "m".into();
                    t.args = strings(&["--model", "user"]);
                }),
                Ok(vec![
                    "--permission-mode",
                    "bypassPermissions",
                    "--model",
                    "user",
                ]),
            ),
            (
                "reject_dashdash",
                target_with("codex", |t| t.args = strings(&["--"])),
                Err("Target 't' args cannot contain the reserved '--' token"),
            ),
            (
                "reject_nul",
                target_with("claude", |t| t.args = strings(&["a\0"])),
                Err("Target 't' args cannot contain NUL bytes"),
            ),
            (
                "reject_codex_cd",
                target_with("codex", |t| t.args = strings(&["--cd=/x"])),
                Err("Codex target 't' args cannot override the workspace root"),
            ),
            (
                "reject_codex_short_c",
                target_with("codex", |t| t.args = strings(&["-Cx"])),
                Err("Codex target 't' args cannot override the workspace root"),
            ),
            (
                "pi_skill_allowed",
                target_with("pi", |t| t.args = strings(&["--skill=x"])),
                Ok(vec!["--skill=x", "--approve"]),
            ),
            (
                "reject_codex_cd_agy_ok",
                target_with("agy", |t| t.args = strings(&["--cd", "x"])),
                Ok(vec!["--dangerously-skip-permissions", "--cd", "x"]),
            ),
        ];
        for (name, target, expected) in cases {
            let expected = expected.map(|args| strings(&args)).map_err(str::to_string);
            assert_eq!(target_args(&target, None), expected, "{name}");
        }
    }

    #[test]
    fn target_args_does_not_leak_env_into_argv() {
        let target = target_with("claude", |t| {
            t.model = "m".into();
            t.env.insert("SECRET".into(), "value".into());
        });
        let args = target_args(&target, None).unwrap();
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("value") || arg.contains("SECRET")),
            "{args:?}"
        );
    }

    // request mapping

    fn request_of(target: &TargetConfig, set: impl FnOnce(&mut AttemptRequest)) -> Request {
        let mut attempt = AttemptRequest::new("p", ".");
        set(&mut attempt);
        build_request(target, &attempt, &LibraryRegistry::new()).unwrap()
    }

    #[test]
    fn a_request_maps_unset_target_fields_to_none() {
        let request = request_of(&target("claude"), |_| {});
        assert_eq!(
            (request.model, request.reasoning, request.system_prompt),
            (None, None, None)
        );
        assert_eq!((request.session_id, request.timeout_s), (None, None));
    }

    #[test]
    fn a_request_carries_target_policy_and_call_values() {
        let target = target_with("claude", |t| {
            t.model = "m".into();
            t.reasoning = "r".into();
            t.system_prompt = "s".into();
        });
        let request = request_of(&target, |a| {
            a.session_id = "sess".into();
            a.timeout_s = 9;
        });
        assert_eq!(request.driver, "claude");
        assert_eq!(
            (
                request.model.as_deref(),
                request.reasoning.as_deref(),
                request.system_prompt.as_deref()
            ),
            (Some("m"), Some("r"), Some("s"))
        );
        assert_eq!(
            (request.session_id.as_deref(), request.timeout_s),
            (Some("sess"), Some(9.0))
        );
    }

    #[test]
    fn a_request_drops_the_fields_that_the_backend_ignored_before() {
        for (backend, field) in [
            ("codex", "system_prompt"),
            ("agy", "reasoning"),
            ("agy", "system_prompt"),
        ] {
            let target = target_with(backend, |t| {
                t.model = "m".into();
                t.reasoning = "r".into();
                t.system_prompt = "s".into();
            });
            let request = request_of(&target, |_| {});
            let value = match field {
                "reasoning" => request.reasoning.clone(),
                _ => request.system_prompt.clone(),
            };
            assert_eq!(value, None, "{backend} {field}");
            assert_eq!(
                request.model.as_deref(),
                if backend == "codex" { None } else { Some("m") }
            );
        }
    }

    #[test]
    fn a_request_keeps_the_fields_that_the_backend_supports() {
        for backend in ["claude", "pi"] {
            let target = target_with(backend, |t| {
                t.reasoning = "r".into();
                t.system_prompt = "s".into();
            });
            let request = request_of(&target, |_| {});
            assert_eq!(request.reasoning.as_deref(), Some("r"), "{backend}");
            assert_eq!(request.system_prompt.as_deref(), Some("s"), "{backend}");
        }
    }

    #[test]
    fn a_codex_profile_target_moves_model_and_reasoning_out_of_the_request() {
        let target = target_with("codex", |t| {
            t.backend_profile = "bp".into();
            t.model = "m".into();
            t.reasoning = "high".into();
        });
        let request = request_of(&target, |_| {});
        assert_eq!((request.model, request.reasoning), (None, None));
    }

    #[test]
    fn codex_target_fields_follow_the_target_args() {
        let target = target_with("codex", |t| {
            t.model = "m".into();
            t.reasoning = "high".into();
            t.args = strings(&["-c", "web_search=live"]);
        });
        let request = request_of(&target, |_| {});
        assert_eq!(
            (request.model.clone(), request.reasoning.clone()),
            (None, None)
        );
        assert_eq!(
            request.args,
            strings(&[
                "--yolo",
                "-c",
                "web_search=live",
                "--model",
                "m",
                "-c",
                "model_reasoning_effort=\"high\""
            ])
        );
    }

    #[test]
    fn the_effective_reasoning_overrides_the_target_and_an_empty_one_clears_it() {
        let target = target_with("claude", |t| t.reasoning = "low".into());
        assert_eq!(
            request_of(&target, |a| a.reasoning = Some("max".into()))
                .reasoning
                .as_deref(),
            Some("max")
        );
        assert_eq!(
            request_of(&target, |a| a.reasoning = Some(String::new())).reasoning,
            None
        );
        let codex = target_with("codex", |t| t.reasoning = "low".into());
        let args = request_of(&codex, |a| a.reasoning = Some("max".into())).args;
        assert!(
            args.contains(&"model_reasoning_effort=\"max\"".to_string()),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg.contains("low")), "{args:?}");
        let cleared = request_of(&codex, |a| a.reasoning = Some(String::new())).args;
        assert!(
            !cleared
                .iter()
                .any(|arg| arg.contains("model_reasoning_effort")),
            "{cleared:?}"
        );
    }

    #[test]
    fn an_unknown_backend_is_rejected_after_the_args_checks() {
        let registry = LibraryRegistry::new();
        let rejection =
            build_request(&target("other"), &AttemptRequest::new("p", "."), &registry).unwrap_err();
        assert_eq!(
            (
                rejection.outcome,
                rejection.error_code.as_str(),
                rejection.error.as_str()
            ),
            (
                DriverOutcome::TargetFatal,
                "invalid_args",
                "Unsupported backend: other"
            )
        );
        let bad_args = target_with("other", |t| t.args = strings(&["--"]));
        let rejection =
            build_request(&bad_args, &AttemptRequest::new("p", "."), &registry).unwrap_err();
        assert!(
            rejection.error.contains("reserved '--' token"),
            "{}",
            rejection.error
        );
    }

    // build_launch against the argv of the Python boundary tests

    fn masked(argv: &[String]) -> Vec<String> {
        let mut out: Vec<String> = argv.to_vec();
        out[0] = Path::new(&argv[0])
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(index) = out.iter().position(|arg| arg == "--log-file") {
            out[index + 1] = "<tmp>".into();
        }
        out
    }

    #[test]
    fn build_launch_argv_equals_the_python_argv() {
        let policy = |args: &[&str]| {
            let args = strings(args);
            move |t: &mut TargetConfig| {
                t.model = "m1".into();
                t.reasoning = "high".into();
                t.system_prompt = "sp".into();
                t.args = args.clone();
            }
        };
        let none = |_: &mut TargetConfig| {};
        let claude = [
            "claude",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
        ];
        let agy = [
            "agy",
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--log-file",
            "<tmp>",
        ];
        let join =
            |head: &[&str], tail: &[&str]| -> Vec<String> { strings(&[head, tail].concat()) };
        let cases: Vec<(&str, TargetConfig, &str, Vec<String>)> = vec![
            (
                "claude-default",
                target_with("claude", none),
                "",
                join(&claude, &["--permission-mode", "bypassPermissions"]),
            ),
            (
                "claude-policy-and-user-args",
                target_with("claude", policy(&["--user-flag"])),
                "",
                join(
                    &claude,
                    &[
                        "--model",
                        "m1",
                        "--effort",
                        "high",
                        "--system-prompt",
                        "sp",
                        "--permission-mode",
                        "bypassPermissions",
                        "--user-flag",
                    ],
                ),
            ),
            (
                "claude-resume",
                target_with("claude", none),
                "sess",
                join(
                    &claude,
                    &["--resume", "sess", "--permission-mode", "bypassPermissions"],
                ),
            ),
            (
                "codex-default",
                target_with("codex", none),
                "",
                strings(&["codex", "exec", "--json", "--yolo", "-"]),
            ),
            (
                "codex-policy-and-user-args",
                target_with("codex", policy(&["--user-flag"])),
                "",
                strings(&[
                    "codex",
                    "exec",
                    "--json",
                    "--yolo",
                    "--user-flag",
                    "--model",
                    "m1",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "-",
                ]),
            ),
            (
                "codex-backend-profile",
                target_with("codex", |t| {
                    t.backend_profile = "prof".into();
                    t.model = "m\"1".into();
                }),
                "",
                strings(&[
                    "codex",
                    "exec",
                    "--json",
                    "--yolo",
                    "--profile",
                    "prof",
                    "--model",
                    "m\"1",
                    "-c",
                    "model=\"m\\\"1\"",
                    "-",
                ]),
            ),
            (
                "codex-backend-profile-model-reasoning",
                target_with("codex", |t| {
                    t.backend_profile = "prof".into();
                    t.model = "m1".into();
                    t.reasoning = "high".into();
                }),
                "",
                strings(&[
                    "codex",
                    "exec",
                    "--json",
                    "--yolo",
                    "--profile",
                    "prof",
                    "--model",
                    "m1",
                    "-c",
                    "model=\"m1\"",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "-",
                ]),
            ),
            (
                "codex-backend-profile-reasoning",
                target_with("codex", |t| {
                    t.backend_profile = "prof".into();
                    t.reasoning = "high".into();
                }),
                "",
                strings(&[
                    "codex",
                    "exec",
                    "--json",
                    "--yolo",
                    "--profile",
                    "prof",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "-",
                ]),
            ),
            (
                "codex-resume",
                target_with("codex", none),
                "sess",
                strings(&["codex", "exec", "--json", "--yolo", "resume", "sess", "-"]),
            ),
            (
                "pi-default",
                target_with("pi", none),
                "",
                strings(&["pi", "--mode", "json", "--approve"]),
            ),
            (
                "pi-approve-after-user-args",
                target_with("pi", policy(&["--user-flag"])),
                "",
                strings(&[
                    "pi",
                    "--mode",
                    "json",
                    "--model",
                    "m1",
                    "--thinking",
                    "high",
                    "--system-prompt",
                    "sp",
                    "--user-flag",
                    "--approve",
                ]),
            ),
            (
                "pi-resume",
                target_with("pi", none),
                "sess",
                strings(&["pi", "--mode", "json", "--session", "sess", "--approve"]),
            ),
            (
                "agy-default",
                target_with("agy", none),
                "",
                join(
                    &agy,
                    &[
                        "--new-project",
                        "--dangerously-skip-permissions",
                        "--print=",
                    ],
                ),
            ),
            (
                "agy-policy-and-user-args",
                target_with("agy", policy(&["--user-flag"])),
                "",
                join(
                    &agy,
                    &[
                        "--new-project",
                        "--model",
                        "m1",
                        "--dangerously-skip-permissions",
                        "--user-flag",
                        "--print=",
                    ],
                ),
            ),
            (
                "agy-resume",
                target_with("agy", none),
                "sess",
                join(
                    &agy,
                    &[
                        "--conversation",
                        "sess",
                        "--dangerously-skip-permissions",
                        "--print=",
                    ],
                ),
            ),
        ];
        for (name, target, session_id, expected) in cases {
            let mut attempt = AttemptRequest::new("PROMPT", ".");
            attempt.session_id = session_id.to_string();
            let launch = build_launch(&target, &attempt).unwrap();
            assert_eq!(masked(&launch.argv), expected, "{name}");
        }
    }

    #[test]
    fn build_launch_rejects_what_execute_rejects() {
        let attempt = AttemptRequest::new("p", ".");
        let error = build_launch(&target("other"), &attempt).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (ErrorCode::InvalidArgs, "Unsupported backend: other")
        );
        let reserved = target_with("claude", |t| t.args = strings(&["--"]));
        assert!(
            build_launch(&reserved, &attempt)
                .unwrap_err()
                .message
                .contains("reserved '--' token")
        );
    }

    #[test]
    fn the_stdin_of_a_launch_is_the_prompt_channel_of_the_backend() {
        let attempt = AttemptRequest::new("PROMPT", ".");
        for backend in ["claude", "codex", "pi", "agy"] {
            let launch = build_launch(&target(backend), &attempt).unwrap();
            let expected = if backend == "agy" {
                "{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n".to_string()
            } else {
                "PROMPT".to_string()
            };
            let stdin = String::from_utf8(launch.stdin.clone().expect("stdin")).unwrap();
            assert_eq!(stdin, expected, "{backend}");
        }
    }

    #[test]
    fn a_launch_never_carries_target_env_values() {
        let target = target_with("claude", |t| {
            t.env.insert("API_TOKEN".into(), "hunter2-value".into());
        });
        let launch = build_launch(&target, &AttemptRequest::new("p", ".")).unwrap();
        assert!(
            !launch.argv.iter().any(|arg| arg.contains("hunter2")),
            "{:?}",
            launch.argv
        );
    }

    // mirror_cancel

    #[tokio::test]
    async fn mirror_cancel_wakes_when_the_source_is_set() {
        let (source, target) = (CancelToken::new(), CancelToken::new());
        let mirror = tokio::spawn({
            let (source, target) = (source.clone(), target.clone());
            async move { mirror_cancel(&source, &target).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!target.is_cancelled());
        source.cancel();
        tokio::time::timeout(Duration::from_secs(1), mirror)
            .await
            .unwrap()
            .unwrap();
        assert!(target.is_cancelled());
    }

    // structured streaming

    fn probe_returning(streaming: Option<bool>, calls: Arc<AtomicUsize>) -> Probe {
        Arc::new(move |_backend: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let mut capabilities = Capabilities::unavailable();
                capabilities.available = true;
                capabilities.structured_streaming = streaming;
                capabilities
            })
        })
    }

    /// A folder with an empty file that resolves as the executable of backend "claude".
    fn fake_executable_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let path = dir.path().join(name);
        std::fs::write(&path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    fn registry_over(dir: &tempfile::TempDir, probe: Probe) -> DriverRegistry {
        DriverRegistry::new()
            .with_search_path(dir.path().to_string_lossy().into_owned())
            .with_probe(probe)
    }

    #[tokio::test]
    async fn structured_streaming_none_reads_false_and_is_not_cached() {
        let (dir, calls) = (fake_executable_dir(), Arc::new(AtomicUsize::new(0)));
        let registry = registry_over(&dir, probe_returning(None, calls.clone()));
        let first = registry
            .supports_structured_streaming(&target("claude"), None)
            .await;
        let second = registry
            .supports_structured_streaming(&target("claude"), None)
            .await;
        assert_eq!(
            (first, second, calls.load(Ordering::SeqCst)),
            (false, false, 2)
        );
    }

    #[tokio::test]
    async fn structured_streaming_bool_is_cached_per_executable() {
        for supported in [true, false] {
            let (dir, calls) = (fake_executable_dir(), Arc::new(AtomicUsize::new(0)));
            let registry = registry_over(&dir, probe_returning(Some(supported), calls.clone()));
            let first = registry
                .supports_structured_streaming(&target("claude"), None)
                .await;
            let second = registry
                .supports_structured_streaming(&target("claude"), None)
                .await;
            assert_eq!(
                (first, second, calls.load(Ordering::SeqCst)),
                (supported, supported, 1)
            );
        }
    }

    #[tokio::test]
    async fn structured_streaming_is_false_when_the_cli_is_missing() {
        let (dir, calls) = (tempfile::tempdir().unwrap(), Arc::new(AtomicUsize::new(0)));
        let registry = DriverRegistry::new()
            .with_search_path(dir.path().to_string_lossy().into_owned())
            .with_probe(probe_returning(Some(true), calls.clone()));
        assert!(
            !registry
                .supports_structured_streaming(&target("claude"), None)
                .await
        );
        assert!(!registry.available(&target("claude")));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn available_is_true_when_the_cli_is_on_the_search_path() {
        let dir = fake_executable_dir();
        let registry = registry_over(&dir, probe_returning(None, Arc::new(AtomicUsize::new(0))));
        assert!(registry.available(&target("claude")));
        assert!(!registry.available(&target("pi")));
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn pending_probe(started: Arc<AtomicBool>, dropped: Arc<AtomicBool>) -> Probe {
        Arc::new(move |_backend: &str| {
            let (started, dropped) = (started.clone(), dropped.clone());
            Box::pin(async move {
                let _guard = DropFlag(dropped);
                started.store(true, Ordering::SeqCst);
                std::future::pending::<Capabilities>().await
            })
        })
    }

    #[tokio::test]
    async fn a_cancel_during_the_probe_reads_false_and_drops_the_probe() {
        let (dir, started, dropped) = (
            fake_executable_dir(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let registry = registry_over(&dir, pending_probe(started.clone(), dropped.clone()));
        let cancel = CancelToken::new();
        let trigger = cancel.clone();
        let flag = started.clone();
        tokio::spawn(async move {
            while !flag.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            trigger.cancel();
        });
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            registry.supports_structured_streaming(&target("claude"), Some(&cancel)),
        )
        .await
        .unwrap();
        assert!(!answer);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(registry.cache.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_caller_that_stops_waiting_drops_the_probe() {
        let (dir, started, dropped) = (
            fake_executable_dir(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let registry = Arc::new(registry_over(
            &dir,
            pending_probe(started.clone(), dropped.clone()),
        ));
        let caller = tokio::spawn({
            let registry = registry.clone();
            async move {
                registry
                    .supports_structured_streaming(&target("claude"), None)
                    .await
            }
        });
        assert!(wait_for_flag(&started).await);
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(wait_for_flag(&dropped).await);
    }

    async fn wait_for_flag(flag: &AtomicBool) -> bool {
        for _ in 0..400 {
            if flag.load(Ordering::SeqCst) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    // reasoning is not rejected for codex, and an unsupported option never reaches a process

    #[tokio::test]
    async fn a_codex_target_is_not_rejected_for_reasoning() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            target_with("codex", |t| {
                t.backend_profile = "bp".into();
                t.model = "m".into();
                t.reasoning = "high".into();
            }),
            target_with("codex", |t| {
                t.backend_profile = "bp".into();
                t.reasoning = "high".into();
            }),
            target_with("codex", |t| {
                t.reasoning = "high".into();
                t.args = strings(&["-c", "web_search=live"]);
            }),
        ];
        for target in cases {
            let attempt = AttemptRequest::new("p", dir.path().join("missing"));
            let result = DriverRegistry::new()
                .execute(&target, attempt, ExecuteHooks::default())
                .await;
            assert_eq!(result.error_code, "bad_cwd", "{target:?}");
        }
    }

    #[tokio::test]
    async fn execute_returns_a_rejection_with_the_session_id_of_the_call() {
        let mut attempt = AttemptRequest::new("p", ".");
        attempt.session_id = "keep-me".into();
        let result = DriverRegistry::new()
            .execute(&target("other"), attempt, ExecuteHooks::default())
            .await;
        assert_eq!(
            result,
            DriverResult::new(
                DriverOutcome::TargetFatal,
                "keep-me",
                "",
                "Unsupported backend: other",
                "invalid_args"
            )
        );
    }

    // runs against the fake CLIs

    const BACKENDS: [&str; 4] = ["claude", "codex", "pi", "agy"];
    const AGY_SESSION: &str = "12345678-1234-1234-1234-123456789abc";

    fn stream_tokens() -> TokenSnapshot {
        tokens(&[("input", 3), ("output", 4)])
    }

    fn streams(backend: &str) -> Vec<String> {
        let lines: Vec<Value> = match backend {
            "claude" => vec![
                json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hi"}, "index": 0}}),
                json!({"type": "stream_event", "event": {"type": "content_block_start", "content_block": {"type": "tool_use", "id": "t1", "name": "Read", "input": {"p": "x"}}}}),
                json!({"type": "stream_event", "event": {"type": "content_block_stop", "index": 1}}),
                json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"p": "x"}}]}}),
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "Final", "session_id": "s-1", "usage": {"input_tokens": 3, "output_tokens": 4}}),
            ],
            "codex" => vec![
                json!({"type": "thread.started", "thread_id": "th-1"}),
                json!({"type": "item.completed", "item": {"type": "agent_message", "id": "m1", "text": "Final"}}),
                json!({"type": "turn.completed", "usage": {"input_tokens": 3, "output_tokens": 4}}),
            ],
            "pi" => vec![
                json!({"type": "session", "id": "pi-1"}),
                json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "Final"}}),
                json!({"type": "tool_execution_start", "toolCallId": "p1", "toolName": "grep", "args": {}}),
                json!({"type": "tool_execution_end", "toolCallId": "p1", "isError": false, "result": "r"}),
                json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "Final"}], "usage": {"input": 3, "output": 4}}}),
            ],
            _ => vec![
                json!({"event": "step_update", "step_update": {"conversation_id": AGY_SESSION, "step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Hi"}}),
                json!({"event": "result", "result": {"conversation_id": AGY_SESSION, "status": "SUCCESS", "response": "Final"}}),
            ],
        };
        lines.iter().map(Value::to_string).collect()
    }

    /// The session ID, the text, and the tokens that each success stream yields.
    fn success(backend: &str) -> (&'static str, &'static str, TokenSnapshot) {
        match backend {
            "claude" => (
                "s-1",
                "Final",
                tokens(&[
                    ("input", 3),
                    ("output", 4),
                    ("cache_read", 0),
                    ("cache_write", 0),
                ]),
            ),
            "codex" => ("th-1", "Final", stream_tokens()),
            "pi" => (
                "pi-1",
                "Final",
                tokens(&[("input", 3), ("output", 4), ("context_used", 7)]),
            ),
            _ => (AGY_SESSION, "Final", TokenSnapshot::default()),
        }
    }

    fn expected_events(backend: &str) -> Vec<Value> {
        let (_, _, final_tokens) = success(backend);
        match backend {
            "claude" => vec![
                json!({"kind": "assistant.message.started", "data": {}}),
                json!({"kind": "assistant.text.delta", "data": {"text": "Hi"}}),
                json!({"kind": "tool.started", "entity_id": "t1", "data": {"tool": "Read", "activity": "tool_call", "input": {"p": "x"}}}),
                json!({"kind": "telemetry.updated", "data": final_tokens.to_json()}),
                json!({"kind": "assistant.message.completed", "data": {}}),
            ],
            "codex" => vec![
                json!({"kind": "assistant.message.started", "entity_id": "m1", "data": {}}),
                json!({"kind": "assistant.text.delta", "entity_id": "m1", "data": {"text": "Final"}}),
                json!({"kind": "assistant.message.completed", "entity_id": "m1", "data": {}}),
                json!({"kind": "telemetry.updated", "data": final_tokens.to_json()}),
            ],
            "pi" => vec![
                json!({"kind": "assistant.text.delta", "data": {"text": "Final"}}),
                json!({"kind": "tool.started", "entity_id": "p1", "data": {"tool": "grep", "activity": "tool_call", "input": {}}}),
                json!({"kind": "tool.completed", "entity_id": "p1", "data": {"status": "completed", "output": "r"}}),
                json!({"kind": "telemetry.updated", "data": final_tokens.to_json()}),
            ],
            _ => vec![
                json!({"kind": "assistant.message.started", "data": {}}),
                json!({"kind": "assistant.text.delta", "data": {"text": "Hi"}}),
                json!({"kind": "assistant.message.completed", "data": {}}),
            ],
        }
    }

    fn auth_output(backend: &str) -> Vec<String> {
        vec![match backend {
            "claude" => json!({"type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key · Please run /login", "session_id": "s-1", "api_error_status": 401}).to_string(),
            "codex" => "ERROR: Not logged in. Run `codex login`".to_string(),
            "pi" => "Error: No API key found for anthropic. Use /login".to_string(),
            _ => "Error: not logged in, authentication failed".to_string(),
        }]
    }

    struct Run {
        result: DriverResult,
        events: Vec<Value>,
        pgids: Vec<u32>,
        record: PathBuf,
        dir: tempfile::TempDir,
    }

    impl Run {
        fn received(&self) -> Value {
            serde_json::from_str(&std::fs::read_to_string(&self.record).unwrap()).unwrap()
        }
    }

    #[derive(Default)]
    struct RunOptions {
        target: Option<TargetConfig>,
        session_id: String,
        timeout_s: u64,
        cwd: Option<PathBuf>,
        exit_code: i64,
        sleep_s: f64,
        no_stub: bool,
        cancel_after_events: Option<usize>,
        reasoning: Option<String>,
        stub_name: Option<String>,
    }

    fn path_with(dir: &Path, base: &str) -> String {
        let separator = if cfg!(windows) { ";" } else { ":" };
        format!("{}{separator}{base}", dir.display())
    }

    async fn run_backend(backend: &str, lines: Vec<String>, options: RunOptions) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.json");
        let stub_dir = if options.no_stub {
            let empty = dir.path().join("empty-bin");
            std::fs::create_dir_all(&empty).unwrap();
            empty
        } else {
            let log_text =
                (backend == "agy").then(|| format!("Created conversation {AGY_SESSION}"));
            stub_cli(
                dir.path(),
                options.stub_name.as_deref().unwrap_or(backend),
                json!({"lines": lines, "exit_code": options.exit_code, "sleep_s": options.sleep_s, "record": record, "log_text": log_text}),
            )
        };
        let path = if options.no_stub {
            stub_dir.to_string_lossy().into_owned()
        } else {
            path_with(&stub_dir, &refract_agent_cli::platform::process_path())
        };
        let cancel = CancelToken::new();
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let pgids: Arc<Mutex<Vec<u32>>> = Arc::default();
        let after = options.cancel_after_events;
        let handler: EventHandler = {
            let (events, cancel) = (events.clone(), cancel.clone());
            Arc::new(move |row| {
                let (events, cancel) = (events.clone(), cancel.clone());
                Box::pin(async move {
                    let count = {
                        let mut seen = events.lock().unwrap();
                        seen.push(row);
                        seen.len()
                    };
                    if Some(count) == after {
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            cancel.cancel();
                        });
                    }
                })
            })
        };
        if after.is_some() {
            // Safety net only: the cancel normally fires once every expected event has arrived.
            let cancel = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                cancel.cancel();
            });
        }
        let on_spawn: SpawnCallback = {
            let pgids = pgids.clone();
            Box::new(move |pid| {
                Box::pin(async move {
                    pgids.lock().unwrap().push(pid);
                })
            })
        };
        let mut attempt = AttemptRequest::new(
            "PROMPT",
            options
                .cwd
                .clone()
                .unwrap_or_else(|| dir.path().to_path_buf()),
        );
        attempt.session_id = options.session_id.clone();
        attempt.timeout_s = options.timeout_s;
        attempt.reasoning = options.reasoning.clone();
        attempt.env.insert("PATH".to_string(), path);
        let target = options
            .target
            .clone()
            .unwrap_or_else(|| target_with(backend, |t| t.id = backend.to_string()));
        let hooks = ExecuteHooks {
            cancel,
            on_event: Some(handler),
            on_spawn: Some(on_spawn),
        };
        let result = DriverRegistry::new().execute(&target, attempt, hooks).await;
        let events = events.lock().unwrap().clone();
        let pgids = pgids.lock().unwrap().clone();
        Run {
            result,
            events,
            pgids,
            record,
            dir,
        }
    }

    fn mask_argv(argv: &[Value], cwd: &Path) -> Vec<String> {
        let mut masked: Vec<String> = argv
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect();
        for (flag, placeholder) in [("--cd", "<cwd>"), ("--log-file", "<tmp>")] {
            if let Some(index) = masked.iter().position(|arg| arg == flag) {
                if flag == "--cd" {
                    assert_eq!(
                        std::fs::canonicalize(&masked[index + 1]).unwrap(),
                        std::fs::canonicalize(cwd).unwrap()
                    );
                }
                masked[index + 1] = placeholder.to_string();
            }
        }
        masked
    }

    fn assert_failure(run: &Run, outcome: DriverOutcome, code: &str) {
        assert_eq!(
            (run.result.outcome, run.result.error_code.as_str()),
            (outcome, code),
            "{:?}",
            run.result
        );
    }

    /// The fake CLI records its own argv, so the first item is the launcher name or script. Compare the tail.
    #[tokio::test]
    async fn the_fake_cli_receives_the_python_argv_after_the_executable() {
        require_python!();
        let policy = |t: &mut TargetConfig| {
            t.model = "m1".into();
            t.reasoning = "high".into();
            t.system_prompt = "sp".into();
            t.args = strings(&["--user-flag"]);
        };
        let cases: Vec<(&str, TargetConfig, &str, Vec<&str>)> = vec![
            (
                "claude",
                target_with("claude", policy),
                "",
                vec![
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    "--model",
                    "m1",
                    "--effort",
                    "high",
                    "--system-prompt",
                    "sp",
                    "--permission-mode",
                    "bypassPermissions",
                    "--user-flag",
                ],
            ),
            (
                "codex",
                target_with("codex", policy),
                "sess",
                vec![
                    "exec",
                    "--json",
                    "--yolo",
                    "--user-flag",
                    "--model",
                    "m1",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "resume",
                    "sess",
                    "-",
                ],
            ),
            (
                "pi",
                target_with("pi", policy),
                "",
                vec![
                    "--mode",
                    "json",
                    "--model",
                    "m1",
                    "--thinking",
                    "high",
                    "--system-prompt",
                    "sp",
                    "--user-flag",
                    "--approve",
                ],
            ),
            (
                "agy",
                target_with("agy", policy),
                "",
                vec![
                    "--output-format",
                    "stream-json",
                    "--input-format",
                    "stream-json",
                    "--log-file",
                    "<tmp>",
                    "--new-project",
                    "--model",
                    "m1",
                    "--dangerously-skip-permissions",
                    "--user-flag",
                    "--print=",
                ],
            ),
        ];
        for (backend, target, session_id, expected) in cases {
            let run = run_backend(
                backend,
                streams(backend),
                RunOptions {
                    target: Some(target),
                    session_id: session_id.into(),
                    ..RunOptions::default()
                },
            )
            .await;
            let argv = run.received()["argv"].as_array().unwrap().clone();
            let masked = mask_argv(&argv, run.dir.path());
            assert!(
                masked.ends_with(&strings(&expected)),
                "{backend}: {masked:?}"
            );
            assert_eq!(
                run.result.outcome,
                DriverOutcome::Success,
                "{backend}: {:?}",
                run.result
            );
        }
    }

    #[tokio::test]
    async fn the_backend_reads_the_prompt_from_its_channel_in_the_working_folder() {
        require_python!();
        for backend in BACKENDS {
            let run = run_backend(backend, streams(backend), RunOptions::default()).await;
            let received = run.received();
            let expected = if backend == "agy" {
                "{\"event\": \"user\", \"message\": {\"content\": [{\"type\": \"text\", \"text\": \"PROMPT\"}]}}\n"
            } else {
                "PROMPT"
            };
            assert_eq!(received["stdin"], json!(expected), "{backend}");
            let cwd = std::fs::canonicalize(received["cwd"].as_str().unwrap()).unwrap();
            assert_eq!(
                cwd,
                std::fs::canonicalize(run.dir.path()).unwrap(),
                "{backend}"
            );
        }
    }

    #[tokio::test]
    async fn each_backend_succeeds_with_its_session_text_and_tokens() {
        require_python!();
        for backend in BACKENDS {
            let run = run_backend(backend, streams(backend), RunOptions::default()).await;
            let (session, text, token_values) = success(backend);
            let mut expected = DriverResult::new(DriverOutcome::Success, session, text, "", "");
            expected.tokens = token_values;
            assert_eq!(run.result, expected, "{backend}");
        }
    }

    #[tokio::test]
    async fn a_missing_cli_is_target_fatal_and_records_no_process() {
        for backend in BACKENDS {
            let run = run_backend(
                backend,
                Vec::new(),
                RunOptions {
                    no_stub: true,
                    ..RunOptions::default()
                },
            )
            .await;
            assert_failure(&run, DriverOutcome::TargetFatal, "missing_cli");
            assert_eq!(
                run.result.error,
                format!("executable '{backend}' was not found")
            );
            assert!(run.pgids.is_empty());
        }
    }

    #[tokio::test]
    async fn a_missing_working_folder_is_request_fatal_and_starts_nothing() {
        require_python!();
        for backend in BACKENDS {
            let missing = tempfile::tempdir().unwrap().path().join("does-not-exist");
            let run = run_backend(
                backend,
                streams(backend),
                RunOptions {
                    cwd: Some(missing),
                    ..RunOptions::default()
                },
            )
            .await;
            assert_failure(&run, DriverOutcome::RequestFatal, "bad_cwd");
            assert_eq!(run.result.error, "cwd is not an existing directory");
            assert!(!run.record.exists());
        }
    }

    #[tokio::test]
    async fn auth_output_is_target_fatal_except_for_agy() {
        require_python!();
        let cases = [
            (
                "claude",
                0,
                DriverOutcome::TargetFatal,
                "auth",
                "Invalid API key · Please run /login",
            ),
            (
                "claude",
                1,
                DriverOutcome::TargetFatal,
                "auth",
                "Invalid API key · Please run /login",
            ),
            (
                "codex",
                0,
                DriverOutcome::TargetFatal,
                "auth",
                "ERROR: Not logged in. Run `codex login`",
            ),
            (
                "codex",
                1,
                DriverOutcome::TargetFatal,
                "auth",
                "ERROR: Not logged in. Run `codex login`",
            ),
            (
                "pi",
                0,
                DriverOutcome::TargetFatal,
                "auth",
                "Error: No API key found for anthropic. Use /login",
            ),
            (
                "pi",
                1,
                DriverOutcome::TargetFatal,
                "auth",
                "Error: No API key found for anthropic. Use /login",
            ),
            ("agy", 0, DriverOutcome::Success, "", ""),
            (
                "agy",
                1,
                DriverOutcome::Retryable,
                "execution_error",
                "command exited with status 1",
            ),
        ];
        for (backend, exit_code, outcome, code, error) in cases {
            let run = run_backend(
                backend,
                auth_output(backend),
                RunOptions {
                    exit_code,
                    ..RunOptions::default()
                },
            )
            .await;
            assert_failure(&run, outcome, code);
            assert_eq!(run.result.error, error, "{backend} {exit_code}");
        }
    }

    #[tokio::test]
    async fn a_nonzero_exit_is_retryable() {
        require_python!();
        let cases = [
            ("claude", "command exited with status 3"),
            ("codex", "command exited with status 3\nboom"),
            ("pi", "command exited with status 3\nboom"),
            ("agy", "command exited with status 3"),
        ];
        for (backend, error) in cases {
            let run = run_backend(
                backend,
                vec!["boom".into()],
                RunOptions {
                    exit_code: 3,
                    ..RunOptions::default()
                },
            )
            .await;
            assert_failure(&run, DriverOutcome::Retryable, "execution_error");
            assert_eq!(run.result.error, error, "{backend}");
        }
    }

    #[tokio::test]
    async fn empty_output_is_retryable_with_no_text() {
        require_python!();
        for backend in BACKENDS {
            let run = run_backend(backend, Vec::new(), RunOptions::default()).await;
            assert_failure(&run, DriverOutcome::Retryable, "no_output");
            assert_eq!(run.result.error, "the CLI produced no assistant text");
            assert_eq!(run.result.text, "");
            assert_eq!(run.result.tokens, TokenSnapshot::default());
        }
    }

    #[tokio::test]
    async fn a_timeout_is_retryable_and_keeps_the_output_read_before_the_deadline() {
        require_python!();
        let runs = futures_join_all(BACKENDS.map(|backend| {
            run_backend(
                backend,
                streams(backend),
                RunOptions {
                    sleep_s: 60.0,
                    timeout_s: 5,
                    ..RunOptions::default()
                },
            )
        }))
        .await;
        for (backend, run) in BACKENDS.iter().zip(runs) {
            assert_failure(&run, DriverOutcome::Retryable, "timeout");
            assert_eq!(run.result.error, "run timed out");
            let (session, text, _) = success(backend);
            assert_eq!(
                (run.result.session_id.as_str(), run.result.text.as_str()),
                (session, text),
                "{backend}"
            );
        }
    }

    async fn futures_join_all<F: std::future::Future>(futures: [F; 4]) -> Vec<F::Output> {
        let [a, b, c, d] = futures;
        let (a, b, c, d) = tokio::join!(a, b, c, d);
        vec![a, b, c, d]
    }

    #[tokio::test]
    async fn a_cancel_returns_cancelled_with_the_output_so_far_and_one_process() {
        require_python!();
        let runs = futures_join_all(BACKENDS.map(|backend| {
            run_backend(
                backend,
                streams(backend),
                RunOptions {
                    sleep_s: 60.0,
                    cancel_after_events: Some(expected_events(backend).len()),
                    ..RunOptions::default()
                },
            )
        }))
        .await;
        for (backend, run) in BACKENDS.iter().zip(runs) {
            let (session, text, token_values) = success(backend);
            let mut expected = DriverResult::new(
                DriverOutcome::Cancelled,
                session,
                text,
                "run cancelled",
                "cancelled",
            );
            expected.tokens = token_values;
            assert_eq!(run.result, expected, "{backend}");
            let kinds: Vec<&Value> = run.events.iter().map(|event| &event["kind"]).collect();
            let wanted: Vec<Value> = expected_events(backend)
                .iter()
                .map(|event| event["kind"].clone())
                .collect();
            assert_eq!(kinds, wanted.iter().collect::<Vec<_>>(), "{backend}");
            assert_eq!(run.pgids.len(), 1, "{backend}");
        }
    }

    #[tokio::test]
    async fn reserved_target_args_are_rejected_before_any_process_starts() {
        require_python!();
        for backend in BACKENDS {
            let target = target_with(backend, |t| {
                t.id = backend.to_string();
                t.args = strings(&["--"]);
            });
            let run = run_backend(
                backend,
                streams(backend),
                RunOptions {
                    target: Some(target),
                    ..RunOptions::default()
                },
            )
            .await;
            assert_failure(&run, DriverOutcome::TargetFatal, "invalid_args");
            assert!(
                run.result.error.contains("reserved '--' token"),
                "{}",
                run.result.error
            );
            assert!(!run.record.exists());
        }
        let codex = target_with("codex", |t| t.args = strings(&["--cd", "/elsewhere"]));
        let run = run_backend(
            "codex",
            streams("codex"),
            RunOptions {
                target: Some(codex),
                ..RunOptions::default()
            },
        )
        .await;
        assert_failure(&run, DriverOutcome::TargetFatal, "invalid_args");
        assert!(
            run.result
                .error
                .contains("cannot override the workspace root")
        );
        assert!(!run.record.exists());
    }

    #[tokio::test]
    async fn an_unsupported_backend_is_target_fatal() {
        let target = target_with("other", |t| t.id = "other".into());
        let run = run_backend(
            "other",
            Vec::new(),
            RunOptions {
                target: Some(target),
                no_stub: true,
                ..RunOptions::default()
            },
        )
        .await;
        assert_failure(&run, DriverOutcome::TargetFatal, "invalid_args");
        assert_eq!(run.result.error, "Unsupported backend: other");
    }

    #[tokio::test]
    async fn each_backend_streams_its_stored_events_and_the_last_telemetry_equals_the_tokens() {
        require_python!();
        for backend in BACKENDS {
            let run = run_backend(backend, streams(backend), RunOptions::default()).await;
            assert_eq!(run.events, expected_events(backend), "{backend}");
            assert!(
                run.events
                    .iter()
                    .all(|event| event.get("parent_entity_id").is_none())
            );
            let telemetry: Vec<&Value> = run
                .events
                .iter()
                .filter(|event| event["kind"] == "telemetry.updated")
                .map(|event| &event["data"])
                .collect();
            let last = telemetry
                .last()
                .map(|data| (*data).clone())
                .unwrap_or_else(|| TokenSnapshot::default().to_json());
            assert_eq!(last, run.result.tokens.to_json(), "{backend}");
        }
    }

    #[tokio::test]
    async fn each_backend_reports_one_positive_process_id() {
        require_python!();
        for backend in BACKENDS {
            let run = run_backend(backend, streams(backend), RunOptions::default()).await;
            assert_eq!(run.pgids.len(), 1, "{backend}");
            assert!(run.pgids[0] > 0, "{backend}");
        }
    }

    fn recorded_argv(run: &Run) -> Vec<String> {
        run.received()["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn the_effective_reasoning_override_reaches_the_fake_cli() {
        require_python!();
        let cases: [(&str, Vec<&str>, Vec<&str>); 3] = [
            ("claude", vec![], vec!["--effort", "max"]),
            ("pi", vec![], vec!["--thinking", "max"]),
            (
                "codex",
                vec!["-c", "web_search=live"],
                vec![
                    "-c",
                    "web_search=live",
                    "--model",
                    "m1",
                    "-c",
                    "model_reasoning_effort=\"max\"",
                ],
            ),
        ];
        for (backend, args, expected) in cases {
            let target = target_with(backend, |t| {
                t.id = backend.to_string();
                t.model = "m1".into();
                t.reasoning = "low".into();
                t.args = strings(&args);
            });
            let run = run_backend(
                backend,
                Vec::new(),
                RunOptions {
                    target: Some(target),
                    reasoning: Some("max".into()),
                    ..RunOptions::default()
                },
            )
            .await;
            let argv = recorded_argv(&run);
            let wanted = strings(&expected);
            assert!(
                argv.windows(wanted.len())
                    .any(|window| window == wanted.as_slice()),
                "{backend}: {argv:?}"
            );
            assert!(!argv.iter().any(|arg| arg == "low"), "{backend}: {argv:?}");
        }
    }

    #[tokio::test]
    async fn an_empty_reasoning_override_clears_the_target_reasoning_and_agy_never_gets_effort() {
        require_python!();
        for (backend, flag) in [
            ("claude", "--effort"),
            ("pi", "--thinking"),
            ("codex", "-c"),
        ] {
            let target = target_with(backend, |t| {
                t.id = backend.to_string();
                t.model = "m1".into();
                t.reasoning = "high".into();
            });
            let run = run_backend(
                backend,
                Vec::new(),
                RunOptions {
                    target: Some(target),
                    reasoning: Some(String::new()),
                    ..RunOptions::default()
                },
            )
            .await;
            let argv = recorded_argv(&run);
            if backend == "codex" {
                assert!(
                    !argv
                        .iter()
                        .any(|arg| arg.contains("model_reasoning_effort")),
                    "{argv:?}"
                );
            } else {
                assert!(!argv.iter().any(|arg| arg == flag), "{backend}: {argv:?}");
            }
        }
        let agy = target_with("agy", |t| {
            t.id = "agy".into();
            t.model = "m1".into();
            t.reasoning = "high".into();
        });
        let run = run_backend(
            "agy",
            Vec::new(),
            RunOptions {
                target: Some(agy),
                reasoning: Some("max".into()),
                ..RunOptions::default()
            },
        )
        .await;
        assert!(!recorded_argv(&run).iter().any(|arg| arg == "--effort"));
    }

    #[tokio::test]
    async fn agy_sends_the_variant_model_and_never_effort() {
        require_python!();
        for variant in ["Gemini 4 Argon (Medium)", "gemini-4-carbon-low"] {
            let target = target_with("agy", |t| {
                t.id = "agy".into();
                t.model = variant.into();
                t.reasoning = "high".into();
            });
            let run = run_backend(
                "agy",
                Vec::new(),
                RunOptions {
                    target: Some(target),
                    reasoning: Some("medium".into()),
                    ..RunOptions::default()
                },
            )
            .await;
            let argv = recorded_argv(&run);
            assert!(
                argv.windows(2)
                    .any(|pair| pair[0] == "--model" && pair[1] == variant),
                "{argv:?}"
            );
            assert!(!argv.iter().any(|arg| arg == "--effort"));
        }
    }

    #[tokio::test]
    async fn the_instruction_files_reach_the_fake_cli() {
        require_python!();
        let dir = tempfile::tempdir().unwrap();
        let mut target = target("claude");
        target.id = "claude".into();
        let stub_dir = stub_cli(
            dir.path(),
            "claude",
            json!({"lines": streams("claude"), "record": dir.path().join("record.json")}),
        );
        let mut attempt = with_instructions(dir.path(), "");
        attempt.env.insert(
            "PATH".into(),
            path_with(&stub_dir, &refract_agent_cli::platform::process_path()),
        );
        let result = DriverRegistry::new()
            .execute(&target, attempt, ExecuteHooks::default())
            .await;
        assert_eq!(result.outcome, DriverOutcome::Success, "{result:?}");
        let record: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("record.json")).unwrap())
                .unwrap();
        let argv: Vec<&str> = record["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        let index = argv
            .iter()
            .position(|arg| *arg == "--append-system-prompt-file")
            .expect("flag");
        assert_eq!(std::fs::read_to_string(argv[index + 1]).unwrap(), TEXT);
    }

    /// Probes of the real worker CLIs. They call paid models, so they run only on request:
    /// `cargo test -p refract --lib runner::drivers::tests::live -- --ignored`.
    mod live {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use super::*;

        const BACKENDS: [&str; 4] = ["claude", "codex", "pi", "agy"];
        const PONG: &str = "Reply with exactly the word PONG and nothing else.";

        async fn run(target: TargetConfig, mut attempt: AttemptRequest) -> DriverResult {
            attempt.timeout_s = 90;
            let hooks = ExecuteHooks {
                cancel: CancelToken::new(),
                on_event: None,
                on_spawn: None,
            };
            DriverRegistry::new().execute(&target, attempt, hooks).await
        }

        /// False for a CLI that is not installed. Any other failure fails the test.
        fn succeeded(label: &str, result: &DriverResult) -> bool {
            if result.outcome != DriverOutcome::Success {
                if ["missing_cli", "bad_cwd"].contains(&result.error_code.as_str()) {
                    eprintln!("skipped: {label}: {}", result.error_code);
                    return false;
                }
                panic!(
                    "{label}: {:?} ({}): {}",
                    result.outcome, result.error_code, result.error
                );
            }
            assert!(!result.text.trim().is_empty(), "{label}: empty text");
            assert!(!result.session_id.trim().is_empty(), "{label}: no session");
            true
        }

        #[tokio::test]
        #[ignore = "live: calls paid models"]
        async fn each_cli_executes_a_prompt() {
            for backend in ["agy", "codex", "claude"] {
                let cwd = std::env::current_dir().unwrap();
                let result = run(target(backend), AttemptRequest::new(PONG, cwd)).await;
                if succeeded(backend, &result) {
                    assert!(result.text.to_uppercase().contains("PONG"), "{backend}");
                }
            }
        }

        /// The marker count of a fresh run and of its resumed run, or None for a CLI that is not installed.
        async fn marker_counts(
            backend: &str,
            cwd: &Path,
            instructions: &str,
            prefix: &str,
        ) -> Option<(usize, usize)> {
            let run_dir = tempfile::tempdir().unwrap();
            let mut session_id = String::new();
            let mut counts = [0; 2];
            for (count, word) in counts.iter_mut().zip(["READY", "AGAIN"]) {
                let prompt = format!("{prefix}Reply with the word {word} and nothing else.");
                let mut attempt = AttemptRequest::new(prompt, cwd);
                attempt.session_id = session_id.clone();
                attempt.instructions = instructions.to_owned();
                attempt.run_dir = Some(run_dir.path().to_path_buf());
                let result = run(target(backend), attempt).await;
                if !succeeded(&format!("{backend} {word}"), &result) {
                    return None;
                }
                *count = result.text.matches("RFX-MARK-7").count();
                session_id = result.session_id;
            }
            Some((counts[0], counts[1]))
        }

        #[tokio::test]
        #[ignore = "live: calls paid models"]
        async fn each_cli_obeys_its_instruction_channel_on_fresh_and_resumed_runs() {
            let instruction = "You must start every reply with the exact token RFX-MARK-7 followed by \
                               a space. Do not omit it on any turn.";
            for backend in BACKENDS {
                let work = tempfile::tempdir().unwrap();
                let Some(mut counts) = marker_counts(backend, work.path(), instruction, "").await
                else {
                    continue;
                };
                // Agy can skip the added folder. Its fallback carries the text in the prompt.
                if backend == "agy" && counts.0 == 0 {
                    let prefix = format!("{instruction}\n\n");
                    let fallback = marker_counts(backend, work.path(), "", &prefix).await;
                    counts = fallback.expect("agy ran before");
                }
                assert_eq!(counts, (1, 1), "{backend}");
            }
        }

        /// Answer each `/ask` request that holds `token` and the question `probe`, and set `received`.
        fn serve_ask(
            listener: TcpListener,
            token: String,
            answer: String,
            received: Arc<AtomicBool>,
        ) {
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut request, mut header, mut length) = (String::new(), String::new(), 0);
                    if reader.read_line(&mut request).is_err() {
                        continue;
                    }
                    while reader.read_line(&mut header).is_ok_and(|read| read > 2) {
                        let lower = header.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        header.clear();
                    }
                    let mut body = vec![0; length];
                    if reader.read_exact(&mut body).is_err() {
                        continue;
                    }
                    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let valid = request.starts_with("POST /ask ")
                        && body["token"] == token.as_str()
                        && body["question"] == "probe";
                    let (status, payload) = if valid {
                        received.store(true, Ordering::SeqCst);
                        ("200 OK", json!({"answer": answer}).to_string())
                    } else {
                        ("403 Forbidden", String::new())
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                }
            });
        }

        /// The `refract` that the CLI runs is the one that `cargo build` wrote next to the test binary.
        #[tokio::test]
        #[ignore = "live: calls paid models"]
        async fn each_cli_reaches_the_coordinator_with_refract_ask() {
            let test_binary = std::env::current_exe().unwrap();
            let binary = format!("refract{}", std::env::consts::EXE_SUFFIX);
            let bin_dir = test_binary
                .ancestors()
                .find(|folder| folder.join(&binary).is_file())
                .expect("run cargo build first");
            let search_path = std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .unwrap()
            .into_string()
            .unwrap();
            let prompt = "This is a bounded command reachability probe, not an implementation task. \
                          Run exactly `refract ask probe` using your shell tool, then reply with exactly its \
                          stdout. Use the inherited environment without inspecting or printing it. Do not \
                          read files, modify files, or change permissions. If shell tools are unavailable or \
                          the command fails, reply with BLOCKED and a short reason. Do not use another tool \
                          to bypass restrictions.";
            for backend in BACKENDS {
                for read_only in [false, true] {
                    let mode = if read_only { "read_only" } else { "normal" };
                    let token = uuid::Uuid::new_v4().to_string();
                    let answer = format!("ASK_OK_{}", uuid::Uuid::new_v4().simple());
                    let received = Arc::new(AtomicBool::new(false));
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let url = format!("http://{}/ask", listener.local_addr().unwrap());
                    serve_ask(listener, token.clone(), answer.clone(), received.clone());
                    let work = tempfile::tempdir().unwrap();
                    let mut attempt = AttemptRequest::new(prompt, work.path());
                    attempt.env = [
                        ("PATH".to_owned(), search_path.clone()),
                        ("REFRACT_ASK_URL".to_owned(), url),
                        ("REFRACT_ASK_TOKEN".to_owned(), token),
                    ]
                    .into();
                    let args: &[&str] = match backend {
                        "claude" if read_only => &["--tools", "Read,Grep,Glob"],
                        "pi" if read_only => &["--tools", "read,grep,find,ls"],
                        _ => &[],
                    };
                    let target = target_with(backend, |t| t.args = strings(args));
                    let result = run(target, attempt).await;
                    // The reports hold no output, environment, or token.
                    let label = format!("{backend}/{mode}");
                    if result.error_code == "missing_cli" {
                        eprintln!("skipped: {label}: missing_cli");
                        continue;
                    }
                    let reached = received.load(Ordering::SeqCst);
                    let succeeded = result.outcome == DriverOutcome::Success;
                    if succeeded && !reached && result.text.contains("BLOCKED") {
                        eprintln!("expected failure: {label}: BLOCKED; listener not reached");
                        continue;
                    }
                    assert!(
                        succeeded && reached && result.text.trim() == answer,
                        "{label}: outcome={:?} code={} listener_reached={reached}",
                        result.outcome,
                        result.error_code
                    );
                }
            }
        }

        #[tokio::test]
        #[ignore = "live: calls paid models"]
        async fn each_cli_returns_token_counters() {
            if std::env::var_os("REFRACT_LIVE_TELEMETRY_OPT_IN").is_none() {
                eprintln!("skipped: set REFRACT_LIVE_TELEMETRY_OPT_IN=1");
                return;
            }
            for backend in BACKENDS {
                let work = tempfile::tempdir().unwrap();
                let attempt = AttemptRequest::new("Reply with exactly: PONG", work.path());
                let result = run(target(backend), attempt).await;
                assert_eq!(
                    result.outcome,
                    DriverOutcome::Success,
                    "{backend} ({}): {}",
                    result.error_code,
                    result.error
                );
                let tokens = &result.tokens;
                assert!(
                    [tokens.context_used, tokens.input, tokens.output]
                        .iter()
                        .any(Option::is_some),
                    "{backend}: no measured context or consumption"
                );
            }
        }
    }
}
