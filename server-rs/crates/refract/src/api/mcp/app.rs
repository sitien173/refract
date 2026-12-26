//! The MCP server, its error boundary, the bearer check, and the runtime
//! token files.
//!
//! `RefractServer` is the rmcp handler. `mcp_router` mounts it at `/mcp` behind three layers. The bearer layer runs
//! first, so no tool code runs for a request that fails it. The transport layer ports the Python transport security.
//! The compat layer closes the wire differences that `spikes/rmcp-tasks/FINDINGS.md` lists.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use refract_agent_cli::transport::BoxFuture;
use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    ContentBlock, CreateTaskResult, DetailedTask, GetTaskParams, GetTaskResult, Implementation,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken, RequestId,
    ServerCapabilities, ServerConfig, Task, TaskPayload, TaskStatus as WireStatus,
    UpdateTaskParams,
};
use rmcp::service::{Peer, RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Map, Value, json};

use crate::api::mcp::responses::{
    MAX_RESPONSE_BYTES, RefractError, ToolResult, envelope_bytes, error_result_text, internal_error,
};
use crate::api::mcp::structured::{is_structured, structured_result};
use crate::api::mcp::tasks::{
    EXTENSION, Intercept, POLL_MS, TTL_MS, TaskError, TaskStatus, TaskView, WaitTasks,
};
use crate::api::mcp::tools::{
    ProgressSink, ToolContext, argument_error, input_schema, tool_definitions,
};
use crate::runtime::Runtime;

/// The name of the MCP bearer token file in the home.
pub const MCP_TOKEN_FILE: &str = "mcp_token";
/// The largest request body, in bytes. A larger body gets 413.
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The server instructions that clients read at the handshake.
pub const INSTRUCTIONS: &str = r#"
Cycle: list(path), then submit(path, agent, prompt), then wait(job_ids), then read result.

Rules:
- Write each prompt so that the worker needs no other context.
- A wait that returns a running job is normal. Call wait again with the same job_ids.
- If wait returns pending_question, call answer(job_id, answer).
- If truncated is true, read the full result at result_path.
- To run a terminal job again, call submit(path, from_job=job_id). Add target to pin a target, or fresh=true for a new worker session.
- After failure_kind context_overflow, submit again with fresh=true.
- For a review job, pass review_of to exclude the backend and model of the reviewed jobs.
- cancel(job_id) stops a queued or running job.
- On session resume, call list(path) and reconcile active jobs before you submit.
- On targets_unavailable, wait retry_after_s seconds. For other errors, follow next_action.
- For plan state, call board_read, board_write, and board_post with the plan slug. submit(phase=N) binds a job to a board phase.
- The plugin hooks register host agents, so no tool opens or closes their jobs.
- checkpoint captures, diffs, and restores project files, inside or outside Git.
- publish_progress is for the hook only. Do not call it."#;

// ---- runtime token files -----------------------------------------------------------------------------------------

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the operating system provides random bytes");
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A random token of 64 hexadecimal characters, as Python `secrets.token_hex(32)`.
pub fn new_token() -> String {
    random_hex(32)
}

/// Atomically write a private UTF-8 text file (mode 0600 on POSIX).
fn write_private_text(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(&format!(
            ".{}.",
            path.file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_default()
        ))
        .suffix(".tmp")
        .tempfile_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.flush()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// The persistent MCP bearer token. The first call creates the private token file.
pub fn load_or_create_mcp_token(path: &Path) -> std::io::Result<String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let token = new_token();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            if let Err(error) = writeln!(file, "{token}").and_then(|()| file.flush()) {
                drop(file);
                let _ = std::fs::remove_file(path);
                return Err(error);
            }
            Ok(token)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = std::fs::read_to_string(path)?.trim().to_owned();
            if existing.is_empty() {
                write_private_text(path, &format!("{token}\n"))?;
                return Ok(token);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(existing)
        }
        Err(error) => Err(error),
    }
}

/// The address that a local client dials for the bind `host`.
pub fn connect_host(host: &str) -> String {
    match host {
        "0.0.0.0" => "127.0.0.1".to_owned(),
        "::" | "[::]" => "::1".to_owned(),
        other => other.to_owned(),
    }
}

/// Atomically publish a fresh private runtime token. It returns the token, or "" when the file cannot be written.
pub fn write_daemon_file(
    path: &Path,
    host: &str,
    port: u16,
    mcp_token: Option<&str>,
    ask_token: Option<&str>,
) -> String {
    let token = new_token();
    let mut payload = Map::new();
    payload.insert("token".into(), json!(token));
    payload.insert("host".into(), json!(host));
    payload.insert("port".into(), json!(port));
    payload.insert("version".into(), json!(crate::VERSION));
    payload.insert("pid".into(), json!(std::process::id()));
    if let Some(value) = mcp_token {
        payload.insert("mcp_token".into(), json!(value));
    }
    if let Some(value) = ask_token {
        payload.insert("ask_token".into(), json!(value));
    }
    let content = serde_json::to_string(&Value::Object(payload)).unwrap_or_default();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| write_private_text(path, &content));
    match written {
        Ok(()) => token,
        Err(error) => {
            tracing::warn!(event = "daemon.token_file_failed", error = %error, "Runtime token file was not written");
            String::new()
        }
    }
}

/// Remove the runtime token file only when this process wrote its token.
pub fn remove_daemon_file(path: &Path, token: &str) {
    let matches = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|value| value.get("token").and_then(Value::as_str) == Some(token));
    if matches {
        let _ = std::fs::remove_file(path);
    }
}

// ---- bearer check ------------------------------------------------------------------------------------------------

/// The bearer settings of the MCP mount.
///
/// The token is required when `enabled` (`mcp_auth`). In remote mode it is also required for a client that is not
/// loopback, and for a loopback client whose Host header is not loopback.
#[derive(Clone, Debug, Default)]
pub struct McpAuth {
    pub enabled: bool,
    pub token: String,
    pub remote_access: bool,
}

impl McpAuth {
    /// The settings of `config`. The token file is created when `mcp_auth` or `remote_access` is on.
    pub fn load(enabled: bool, remote_access: bool, home: &Path) -> std::io::Result<Self> {
        let token = if enabled || remote_access {
            load_or_create_mcp_token(&home.join(MCP_TOKEN_FILE))?
        } else {
            String::new()
        };
        Ok(Self {
            enabled,
            token,
            remote_access,
        })
    }

    fn requires_bearer(&self, request: &Request) -> bool {
        self.enabled || (self.remote_access && !is_loopback_request(request))
    }
}

/// True for a host text such as `127.0.0.1:8765`, `[::1]:80`, or `LocalHost`.
pub fn is_loopback_host(value: &str) -> bool {
    let name = if let Some(rest) = value.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, _)) => inner,
            None => return false,
        }
    } else if value.matches(':').count() == 1 {
        value.split_once(':').map_or(value, |(name, _)| name)
    } else {
        value
    };
    if name.eq_ignore_ascii_case("localhost") {
        return true;
    }
    name.parse::<IpAddr>()
        .is_ok_and(|address| address.to_canonical().is_loopback())
}

fn is_loopback_client(request: &Request) -> bool {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(address)| address.ip().to_canonical().is_loopback())
}

/// True when the client address is loopback and every Host header names a loopback host.
pub fn is_loopback_request(request: &Request) -> bool {
    let hosts: Vec<&HeaderValue> = request.headers().get_all(header::HOST).iter().collect();
    is_loopback_client(request)
        && !hosts.is_empty()
        && hosts
            .iter()
            .all(|host| host.to_str().is_ok_and(is_loopback_host))
}

/// Exactly one Authorization header, scheme `bearer` in any case, and a constant-time token compare.
fn authorized(request: &Request, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let values: Vec<&HeaderValue> = request
        .headers()
        .get_all(header::AUTHORIZATION)
        .iter()
        .collect();
    if values.len() != 1 {
        return false;
    }
    let bytes = values[0].as_bytes();
    let Some(space) = bytes.iter().position(|byte| *byte == b' ') else {
        return false;
    };
    let (scheme, supplied) = (&bytes[..space], &bytes[space + 1..]);
    if !scheme.eq_ignore_ascii_case(b"bearer") {
        return false;
    }
    let expected = expected.as_bytes();
    let mut difference = u8::from(supplied.len() != expected.len());
    for index in 0..supplied.len().max(expected.len()) {
        difference |=
            supplied.get(index).copied().unwrap_or(0) ^ expected.get(index).copied().unwrap_or(0);
    }
    difference == 0
}

async fn bearer(State(auth): State<Arc<McpAuth>>, request: Request, next: Next) -> Response {
    if auth.requires_bearer(&request) && !authorized(&request, &auth.token) {
        // Read the body before the answer. A reply while the client still writes resets the connection on Windows.
        let _ = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await;
        let mut response = Response::new(Body::from(r#"{"error":"Unauthorized"}"#));
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    next.run(request).await
}

// ---- transport security ------------------------------------------------------------------------------------------

const ALLOWED_HOSTS: [&str; 3] = ["127.0.0.1:*", "localhost:*", "[::1]:*"];
const ALLOWED_ORIGINS: [&str; 3] = ["http://127.0.0.1:*", "http://localhost:*", "http://[::1]:*"];

fn matches_pattern(value: &str, allowed: &[&str]) -> bool {
    allowed.iter().any(|pattern| {
        value == *pattern
            || pattern.strip_suffix(":*").is_some_and(|base| {
                value
                    .strip_prefix(base)
                    .is_some_and(|rest| rest.starts_with(':'))
            })
    })
}

fn text_response(status: StatusCode, text: &'static str) -> Response {
    let mut response = Response::new(Body::from(text));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// The Python transport security: a JSON content type for each POST, a size limit, and, for a loopback bind, the
/// Host and Origin allow lists that stop DNS rebinding.
async fn transport(State(protect): State<bool>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if request.method() == Method::POST {
        let json_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
        if !json_type {
            return text_response(StatusCode::BAD_REQUEST, "Invalid Content-Type header");
        }
    }
    if protect {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if host.is_empty() || !matches_pattern(host, &ALLOWED_HOSTS) {
            return text_response(StatusCode::MISDIRECTED_REQUEST, "Invalid Host header");
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let origin = origin.to_str().unwrap_or("");
            if !origin.is_empty() && !matches_pattern(origin, &ALLOWED_ORIGINS) {
                return text_response(StatusCode::FORBIDDEN, "Invalid Origin header");
            }
        }
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|size| size > MAX_BODY_BYTES) {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return text_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    };
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

// ---- wire compatibility ------------------------------------------------------------------------------------------

/// Apply `patch` to every JSON-RPC message in a JSON body or in the data lines of an SSE body.
fn map_messages(text: &str, sse: bool, patch: &dyn Fn(&mut Value)) -> String {
    let apply = |raw: &str| -> String {
        match serde_json::from_str::<Value>(raw) {
            Ok(mut message) => {
                patch(&mut message);
                message.to_string()
            }
            Err(_) => raw.to_owned(),
        }
    };
    if !sse {
        return apply(text);
    }
    text.split('\n')
        .map(|line| match line.strip_prefix("data:") {
            Some(rest) if !rest.trim().is_empty() => format!("data: {}", apply(rest.trim())),
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Python lists only the 2026-07-28 revision in `server/discover` and in -32022 `data.supported`.
fn modern_only(versions: &mut Value) {
    if let Some(list) = versions.as_array_mut() {
        list.retain(|version| version.as_str().is_some_and(|text| text >= "2026-07-28"));
    }
}

enum Rewrite {
    None,
    Cancel(String),
    Discover,
}

/// Compatibility layer in front of rmcp. Each part closes one difference from the Python server.
///   1. A 2026-07-28 `tasks/*` request without `Mcp-Name` gets `Mcp-Name` = `params.taskId`.
///   2. A `tasks/*` request without the tasks capability in `_meta` gets that capability added.
///   3. A `tasks/cancel` result carries the task fields.
///   4. `server/discover` and -32022 list only 2026-07-28.
///   5. `DELETE` of a session answers 200.
async fn compat(State(tasks): State<Arc<WaitTasks>>, request: Request, next: Next) -> Response {
    let (mut parts, mut body) = request.into_parts();
    let delete = parts.method == Method::DELETE;
    let mut rewrite = Rewrite::None;
    let modern = parts
        .headers
        .get("mcp-protocol-version")
        .is_some_and(|value| value == "2026-07-28");
    if parts.method == Method::POST && modern {
        let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return text_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
            }
        };
        let mut out = bytes.clone();
        if let Ok(mut message) = serde_json::from_slice::<Value>(&bytes) {
            let method = message["method"].as_str().unwrap_or("").to_owned();
            if method == "server/discover" {
                rewrite = Rewrite::Discover;
            }
            if matches!(
                method.as_str(),
                "tasks/get" | "tasks/update" | "tasks/cancel"
            ) {
                if let Some(task_id) = message["params"]["taskId"].as_str().map(str::to_owned) {
                    if !parts.headers.contains_key("mcp-name")
                        && let Ok(value) = HeaderValue::from_str(&task_id)
                    {
                        parts
                            .headers
                            .insert(HeaderName::from_static("mcp-name"), value);
                    }
                    if method == "tasks/cancel" {
                        rewrite = Rewrite::Cancel(task_id);
                    }
                }
                if let Some(meta) = message["params"]["_meta"].as_object_mut()
                    && let Some(capabilities) = meta
                        .entry("io.modelcontextprotocol/clientCapabilities")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                {
                    let extensions = capabilities
                        .entry("extensions")
                        .or_insert_with(|| json!({}));
                    if let Some(extensions) = extensions.as_object_mut() {
                        extensions.entry(EXTENSION).or_insert_with(|| json!({}));
                    }
                    out = serde_json::to_vec(&message)
                        .map(Into::into)
                        .unwrap_or(bytes);
                }
            }
        }
        body = Body::from(out);
    }
    let mut response = next.run(Request::from_parts(parts, body)).await;
    if delete && response.status() == StatusCode::ACCEPTED {
        *response.status_mut() = StatusCode::OK;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let sse = content_type.starts_with("text/event-stream");
    let json_error = response.status() == StatusCode::BAD_REQUEST
        && content_type.starts_with("application/json");
    // Only short responses are buffered: a discover or cancel answer, or a JSON 400. A streaming call is not.
    type Patch = Box<dyn Fn(&mut Value) + Send>;
    let buffered: Option<Patch> = match rewrite {
        Rewrite::Cancel(id) if response.status() == StatusCode::OK => {
            tasks.snapshot(&id).map(|task| {
                let fields = task.fields("complete");
                Box::new(move |message: &mut Value| {
                    if let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) {
                        result.extend(fields.clone());
                    }
                }) as Patch
            })
        }
        Rewrite::Discover if response.status() == StatusCode::OK => {
            Some(Box::new(|message: &mut Value| {
                if let Some(versions) = message.pointer_mut("/result/supportedVersions") {
                    modern_only(versions);
                }
            }))
        }
        _ if json_error => Some(Box::new(|message: &mut Value| {
            if message.pointer("/error/code") == Some(&json!(-32022))
                && let Some(supported) = message.pointer_mut("/error/data/supported")
            {
                modern_only(supported);
            }
        })),
        _ => None,
    };
    if let Some(patch) = buffered {
        let (mut head, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES)
            .await
            .unwrap_or_default();
        let text = map_messages(&String::from_utf8_lossy(&bytes), sse, patch.as_ref());
        head.headers.remove(header::CONTENT_LENGTH);
        response = Response::from_parts(head, Body::from(text));
    }
    response
}

// ---- the handler -------------------------------------------------------------------------------------------------

/// How a tool call runs. The default is `tools::call`. A test replaces it.
type Dispatch = Arc<
    dyn Fn(ToolContext, String, Map<String, Value>) -> BoxFuture<'static, Option<ToolResult>>
        + Send
        + Sync,
>;

fn default_dispatch() -> Dispatch {
    Arc::new(|ctx, name, args| {
        Box::pin(async move { crate::api::mcp::tools::call(ctx, &name, args).await })
    })
}

struct PeerProgress {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

impl ProgressSink for PeerProgress {
    fn report(&self, progress: f64, message: String) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self
                .peer
                .notify_progress(
                    ProgressNotificationParam::new(self.token.clone(), progress)
                        .with_message(message),
                )
                .await;
        })
    }
}

/// Aborts the task when the guard drops, so a cancelled request stops its handler.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, tokio::task::JoinError>;

    fn poll(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        Pin::new(&mut self.0).poll(context)
    }
}

fn request_id_text(id: &RequestId) -> String {
    match id {
        RequestId::Number(number) => number.to_string(),
        RequestId::String(text) => text.to_string(),
    }
}

fn error_result(error: &RefractError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error_result_text(error))])
}

fn success_result(name: &str, text: &str) -> CallToolResult {
    let structured = is_structured(name);
    if envelope_bytes(text, false, structured) >= MAX_RESPONSE_BYTES {
        return error_result(&RefractError::new(
            "response_too_large",
            "The response exceeds the supported size limit.",
            "Use the dashboard to inspect or reduce the oversized data before retrying.",
        ));
    }
    let mut result = CallToolResult::success(vec![ContentBlock::text(text.to_owned())]);
    if structured {
        result.structured_content = structured_result(text).map(Value::Object);
    }
    result
}

/// The result for a tool name that the server does not have. Python `mcp` 2.3.0 words this error in a way that the
/// error boundary does not recognize, so the wire answer is `internal_error` with the request ID, and so is this one.
fn unknown_tool(request_id: &str) -> CallToolResult {
    tracing::warn!(
        event = "mcp.tool_error_sanitized",
        request_id,
        "MCP tool returned an unrecognized error"
    );
    error_result(&internal_error(request_id))
}

fn wire_status(status: TaskStatus) -> WireStatus {
    match status {
        TaskStatus::Working => WireStatus::Working,
        TaskStatus::Completed => WireStatus::Completed,
        TaskStatus::Failed => WireStatus::Failed,
        TaskStatus::Cancelled => WireStatus::Cancelled,
    }
}

fn task_wire(view: &TaskView) -> Task {
    let task = Task::new(
        &view.task_id,
        wire_status(view.status),
        view.created_at.clone(),
        view.last_updated_at.clone(),
    )
    .with_ttl_ms(TTL_MS)
    .with_poll_interval_ms(POLL_MS);
    match &view.status_message {
        Some(message) => task.with_status_message(message.clone()),
        None => task,
    }
}

fn task_error(error: TaskError) -> McpError {
    match error {
        TaskError::Unknown => McpError::invalid_params("Unknown task ID", None),
        TaskError::Internal(_) => McpError::internal_error("Internal error", None),
    }
}

/// The rmcp handler of the Refract tools and the tasks extension.
#[derive(Clone)]
pub struct RefractServer {
    runtime: Arc<Runtime>,
    tasks: Arc<WaitTasks>,
    dispatch: Dispatch,
}

impl RefractServer {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        Self {
            runtime,
            tasks: Arc::new(WaitTasks::new()),
            dispatch: default_dispatch(),
        }
    }

    /// Replace the tool dispatch, for a test of the panic boundary.
    #[cfg(test)]
    fn with_dispatch(mut self, dispatch: Dispatch) -> Self {
        self.dispatch = dispatch;
        self
    }

    /// The error boundary of a tool call: argument checks, the panic guard, and the response limit.
    async fn run_tool(
        &self,
        name: &str,
        args: Map<String, Value>,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResult {
        let request_id = request_id_text(&context.id);
        if name == "submit" && args.contains_key("workflow") {
            return error_result(&RefractError::invalid_request(
                "submit no longer accepts workflow.",
                "Pass agent instead of workflow. Call list for the agent names.",
            ));
        }
        match input_schema(name) {
            None => return unknown_tool(&request_id),
            Some(schema) if argument_error(schema, &args) => {
                return error_result(&RefractError::invalid_request(
                    crate::api::mcp::responses::INVALID_TOOL_ARGUMENTS,
                    crate::api::mcp::responses::INVALID_TOOL_ARGUMENTS_ACTION,
                ));
            }
            Some(_) => {}
        }
        let mut tool_context = ToolContext::new(self.runtime.clone(), request_id.clone());
        if let Some(token) = context.meta.get_progress_token() {
            tool_context.progress = Some(Arc::new(PeerProgress {
                peer: context.peer.clone(),
                token,
            }));
        }
        let handle = AbortOnDrop(tokio::spawn((self.dispatch)(
            tool_context,
            name.to_owned(),
            args,
        )));
        match handle.await {
            Ok(Some(Ok(text))) => success_result(name, &text),
            Ok(Some(Err(error))) => error_result(&error.into_refract(&request_id)),
            Ok(None) => unknown_tool(&request_id),
            Err(error) => {
                tracing::warn!(
                    event = "mcp.request_failed",
                    request_id = request_id.as_str(),
                    error_type = if error.is_panic() {
                        "panic"
                    } else {
                        "cancelled"
                    },
                    "MCP request failed before tool dispatch"
                );
                error_result(&internal_error(&request_id))
            }
        }
    }
}

impl ServerHandler for RefractServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_server_info(
            Implementation::new("refract", crate::VERSION).with_title("Refract job queue"),
        )
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(tool_definitions().to_vec())
            .with_ttl_ms(300_000)
            .with_cache_scope(CacheScope::Private))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.to_string();
        let args = request.arguments.clone().unwrap_or_default();
        let declared = context
            .meta
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks());
        match self
            .tasks
            .intercept(&self.runtime, &name, &args, declared)
            .await
        {
            Intercept::Complete(text) => {
                return Ok(success_result(&name, &text).into());
            }
            Intercept::Created(view) => {
                return Ok(CallToolResponse::Task(CreateTaskResult::new(task_wire(
                    &view,
                ))));
            }
            Intercept::Declined => {}
        }
        Ok(self.run_tool(&name, args, &context).await.into())
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        let view = self
            .tasks
            .get(&self.runtime, &request.task_id)
            .await
            .map_err(task_error)?;
        let payload = match view.status {
            TaskStatus::Completed => TaskPayload::Completed {
                result: view.result.clone().unwrap_or_default(),
            },
            TaskStatus::Failed => TaskPayload::Failed {
                error: view.error.clone().unwrap_or_default(),
            },
            TaskStatus::Cancelled => TaskPayload::Cancelled,
            TaskStatus::Working => TaskPayload::Working,
        };
        Ok(GetTaskResult::new(DetailedTask::new(
            task_wire(&view),
            payload,
        )))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.tasks.update(&request.task_id).map_err(task_error)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.tasks
            .cancel(&request.task_id)
            .map(|_| ())
            .map_err(task_error)
    }
}

// ---- the router --------------------------------------------------------------------------------------------------

/// The MCP router of the daemon at `/mcp`. It reads the bearer settings and the token file from the runtime config.
pub fn mcp_router(runtime: Arc<Runtime>) -> Router {
    let config = runtime.current();
    let home: PathBuf = runtime
        .database
        .results_dir()
        .parent()
        .map_or_else(|| config.home.clone(), Path::to_path_buf);
    let auth = McpAuth::load(config.mcp_auth, config.remote_access, &home).unwrap_or_else(|error| {
        tracing::error!(event = "daemon.mcp_token_failed", error = %error, "The MCP token file is not usable");
        McpAuth { enabled: true, token: String::new(), remote_access: config.remote_access }
    });
    let loopback_bind = is_loopback_bind(&config.host);
    router_for(RefractServer::new(runtime), auth, loopback_bind)
}

/// The sessions of handshake-era clients. An idle session never expires.
fn session_manager() -> LocalSessionManager {
    let mut manager = LocalSessionManager::default();
    manager.session_config.keep_alive = None;
    // No priming event on request-wise streams either (see with_sse_retry in router_for).
    manager.session_config.sse_retry = None;
    manager
}

/// The router for `server` with the bearer settings `auth`. `loopback_bind` turns on the Host and Origin checks.
pub fn router_for(server: RefractServer, auth: McpAuth, loopback_bind: bool) -> Router {
    let tasks = server.tasks.clone();
    // Stateful sessions with SSE for handshake-era clients, JSON for 2026-07-28 requests, and no idle timeout.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(true)
        .with_json_response(true)
        // Python sends no priming event, and the dashboard client reads the first data line.
        .with_sse_retry(None)
        .disable_allowed_hosts();
    let manager = session_manager();
    let service = StreamableHttpService::new(move || Ok(server.clone()), Arc::new(manager), config);
    Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(tasks, compat))
        .layer(middleware::from_fn_with_state(loopback_bind, transport))
        // The bearer layer is added last, so it runs first.
        .layer(middleware::from_fn_with_state(Arc::new(auth), bearer))
}

/// True when `host` names the loopback interface.
pub fn is_loopback_bind(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
pub(crate) mod test_http {
    //! A minimal HTTP/1.1 client over a raw TCP stream, for tests of the real router.

    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    pub struct Reply {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Reply {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    fn dechunk(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut rest = raw;
        loop {
            let Some(end) = rest.windows(2).position(|pair| pair == b"\r\n") else {
                return out;
            };
            let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..end]).trim(), 16)
                .unwrap_or(0);
            if size == 0 {
                return out;
            }
            out.extend_from_slice(&rest[end + 2..end + 2 + size]);
            rest = &rest[end + 2 + size + 2..];
        }
    }

    /// Send one request with `Connection: close` and read the whole reply.
    pub async fn request(
        address: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Reply {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            head.push_str(&format!("Host: {address}\r\n"));
        }
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        let _ = stream.write_all(body).await;
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await;
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("a reply with headers");
        let text = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = text.lines();
        let status = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
            .collect();
        let chunked = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding") && value.contains("chunked")
        });
        let payload = &raw[split + 4..];
        let body = if chunked {
            dechunk(payload)
        } else {
            payload.to_vec()
        };
        Reply {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::test_http::{Reply, request};
    use super::*;
    use crate::api::mcp::tools::tool_names;
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    const PYTHON_TOOLS: [&str; 10] = [
        "submit",
        "wait",
        "cancel",
        "answer",
        "list",
        "publish_progress",
        "board_read",
        "board_write",
        "board_post",
        "checkpoint",
    ];

    /// Serve `router` on a free loopback port.
    async fn serve_on_loopback(router: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        address
    }

    /// A 2026-07-28 request.
    async fn post(
        address: SocketAddr,
        method: &str,
        params: Value,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut meta = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "refract-test", "version": "0"},
        });
        let mut params = params;
        params["_meta"] = meta.take();
        let body =
            json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string();
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", method),
        ];
        let name = params["name"].as_str().unwrap_or("").to_owned();
        if method == "tools/call" {
            headers.push(("Mcp-Name", name.as_str()));
        }
        headers.extend_from_slice(extra);
        request(address, "POST", "/mcp", &headers, body.as_bytes()).await
    }

    fn rpc(reply: &Reply) -> Value {
        let text = reply
            .body
            .lines()
            .find_map(|line| {
                line.strip_prefix("data:")
                    .map(str::trim)
                    .filter(|data| !data.is_empty())
            })
            .unwrap_or(&reply.body);
        serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {}", reply.body))
    }

    fn call_params(name: &str, arguments: Value) -> Value {
        json!({"name": name, "arguments": arguments})
    }

    fn error_payload(reply: &Reply) -> Value {
        let message = rpc(reply);
        assert_eq!(message["result"]["isError"], json!(true), "{message}");
        serde_json::from_str(message["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn counting(counter: Arc<AtomicUsize>, panic_on: &'static str) -> Dispatch {
        Arc::new(move |ctx, name, args| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if name == panic_on {
                    panic!("handler failure that the client must not see");
                }
                crate::api::mcp::tools::call(ctx, &name, args).await
            })
        })
    }

    async fn started() -> (Harness, Arc<ClosureDrivers>) {
        let drivers = ClosureDrivers::succeeding();
        (Harness::start(drivers.clone()).await, drivers)
    }

    #[tokio::test]
    async fn the_bearer_check_runs_before_any_tool_code() {
        let (harness, drivers) = started().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let server = RefractServer::new(harness.runtime.clone())
            .with_dispatch(counting(counter.clone(), ""));
        let auth = McpAuth {
            enabled: true,
            token: "secret-token".into(),
            remote_access: false,
        };
        let address = serve_on_loopback(router_for(server, auth, true)).await;
        let submit = call_params(
            "submit",
            json!({"path": harness.dir.path().join("repo").to_string_lossy(), "agent": "worker", "prompt": "x"}),
        );
        for bearer in [
            None,
            Some("Bearer wrong"),
            Some("Basic secret-token"),
            Some("secret-token"),
            Some("Bearer"),
        ] {
            let extra: Vec<(&str, &str)> = bearer
                .map(|value| ("Authorization", value))
                .into_iter()
                .collect();
            let reply = post(address, "tools/call", submit.clone(), &extra).await;
            assert_eq!(reply.status, 401, "{bearer:?}");
            assert_eq!(reply.body, r#"{"error":"Unauthorized"}"#);
            assert_eq!(reply.header("www-authenticate"), Some("Bearer"));
            assert_eq!(reply.header("cache-control"), Some("no-store"));
        }
        let duplicate = [
            ("Authorization", "Bearer secret-token"),
            ("Authorization", "Bearer secret-token"),
        ];
        assert_eq!(
            post(address, "tools/call", submit.clone(), &duplicate)
                .await
                .status,
            401
        );
        assert_eq!(request(address, "GET", "/mcp", &[], b"").await.status, 401);
        assert_eq!(
            request(address, "DELETE", "/mcp", &[], b"").await.status,
            401
        );
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "a tool ran for an unauthorized request"
        );
        assert_eq!(drivers.call_count(), 0);
        let allowed = post(
            address,
            "tools/call",
            submit,
            &[("Authorization", "bearer secret-token")],
        )
        .await;
        assert_eq!(allowed.status, 200, "{}", allowed.body);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let job = serde_json::from_str::<Value>(
            rpc(&allowed)["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert!(job["job"]["id"].is_string());
    }

    #[tokio::test]
    async fn remote_mode_needs_the_bearer_for_a_foreign_host_only() {
        let (harness, _drivers) = started().await;
        let server = RefractServer::new(harness.runtime.clone());
        let auth = McpAuth {
            enabled: false,
            token: "secret-token".into(),
            remote_access: true,
        };
        let address = serve_on_loopback(router_for(server, auth, false)).await;
        let list = call_params(
            "list",
            json!({"path": harness.dir.path().join("repo").to_string_lossy()}),
        );
        assert_eq!(
            post(address, "tools/call", list.clone(), &[]).await.status,
            200
        );
        let foreign = [("Host", "daemon.example:8765")];
        assert_eq!(
            post(address, "tools/call", list.clone(), &foreign)
                .await
                .status,
            401
        );
        let with_token = [
            ("Host", "daemon.example:8765"),
            ("Authorization", "Bearer secret-token"),
        ];
        assert_eq!(
            post(address, "tools/call", list, &with_token).await.status,
            200
        );
    }

    #[tokio::test]
    async fn a_handler_panic_returns_internal_error_with_a_request_id_and_the_daemon_keeps_serving()
    {
        let (harness, _drivers) = started().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let server = RefractServer::new(harness.runtime.clone())
            .with_dispatch(counting(counter.clone(), "list"));
        let address = serve_on_loopback(router_for(server, McpAuth::default(), true)).await;
        let path = harness
            .dir
            .path()
            .join("repo")
            .to_string_lossy()
            .into_owned();
        for attempt in 0..2 {
            let reply = post(
                address,
                "tools/call",
                call_params("list", json!({"path": path})),
                &[],
            )
            .await;
            assert_eq!(reply.status, 200);
            let payload = error_payload(&reply);
            assert_eq!(payload["code"], json!("internal_error"));
            assert_eq!(
                payload["message"],
                json!("An unexpected internal error occurred. Request ID: 7."),
                "attempt {attempt}"
            );
            assert!(!reply.body.contains("must not see"));
            // The daemon still answers another tool and the same tool of the next request.
            let other = post(
                address,
                "tools/call",
                call_params("cancel", json!({"job_id": "missing"})),
                &[],
            )
            .await;
            assert_eq!(error_payload(&other)["code"], json!("unknown_job"));
        }
        assert_eq!(counter.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn the_error_boundary_answers_bad_calls_without_running_a_tool() {
        let (harness, _drivers) = started().await;
        let counter = Arc::new(AtomicUsize::new(0));
        let server = RefractServer::new(harness.runtime.clone())
            .with_dispatch(counting(counter.clone(), ""));
        let address = serve_on_loopback(router_for(server, McpAuth::default(), true)).await;
        let workflow = post(
            address,
            "tools/call",
            call_params("submit", json!({"path": "x", "workflow": "w"})),
            &[],
        )
        .await;
        let payload = error_payload(&workflow);
        assert_eq!(payload["code"], json!("invalid_request"));
        assert_eq!(
            payload["message"],
            json!("submit no longer accepts workflow.")
        );
        assert_eq!(
            payload["next_action"],
            json!("Pass agent instead of workflow. Call list for the agent names.")
        );
        for (name, arguments) in [
            ("list", json!({})),
            ("list", json!({"path": "x", "extra": 1})),
            ("list", json!({"path": 5})),
            ("wait", json!({"job_ids": ["a"], "timeout_s": 3601})),
            ("cancel", json!({"job_id": ""})),
        ] {
            let payload = error_payload(
                &post(
                    address,
                    "tools/call",
                    call_params(name, arguments.clone()),
                    &[],
                )
                .await,
            );
            assert_eq!(
                payload["code"],
                json!("invalid_request"),
                "{name} {arguments}"
            );
            assert_eq!(payload["message"], json!("Tool arguments are invalid."));
        }
        let unknown =
            error_payload(&post(address, "tools/call", call_params("nope", json!({})), &[]).await);
        assert_eq!(unknown["code"], json!("internal_error"));
        assert_eq!(
            unknown["message"],
            json!("An unexpected internal error occurred. Request ID: 7.")
        );
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_tool_list_has_the_ten_tools_and_the_cache_hint() {
        let (harness, _drivers) = started().await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        let reply = post(address, "tools/list", json!({}), &[]).await;
        assert_eq!(reply.status, 200);
        let result = rpc(&reply)["result"].clone();
        assert_eq!(result["ttlMs"], json!(300_000));
        assert_eq!(result["cacheScope"], json!("private"));
        let tools = result["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, PYTHON_TOOLS);
        assert_eq!(tool_names(), PYTHON_TOOLS);
        // The served description is the Python text of the tool list, byte for byte.
        for (served, own) in tools.iter().zip(tool_definitions()) {
            let own = serde_json::to_value(own).unwrap();
            for field in [
                "name",
                "title",
                "description",
                "inputSchema",
                "outputSchema",
                "annotations",
            ] {
                assert_eq!(served.get(field), own.get(field), "{} {field}", own["name"]);
            }
        }
        let submit = &tools[0];
        assert!(
            submit["description"]
                .as_str()
                .unwrap()
                .starts_with("Queue a coding job in the project that contains path:")
        );
        assert!(
            submit["description"]
                .as_str()
                .unwrap()
                .ends_with("Returns {job}.")
        );
    }

    #[tokio::test]
    async fn a_handshake_reply_has_no_empty_priming_event_like_python() {
        let (harness, _drivers) = started().await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "refract-test", "version": "0"},
            },
        })
        .to_string();
        let headers = [
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        let reply = request(address, "POST", "/mcp", &headers, body.as_bytes()).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        // The dashboard client reads the first data line, so it must hold the JSON-RPC result.
        let first = reply
            .body
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .map(str::trim);
        assert!(
            first.is_some_and(|data| data.starts_with('{')),
            "{}",
            reply.body
        );
        assert!(
            !reply.body.lines().any(|line| line.starts_with("retry:")),
            "{}",
            reply.body
        );
        // A request inside the session, as the e2e helpers send it.
        let session = reply
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("mcp-session-id"))
            .map(|(_, value)| value.clone())
            .expect("session id header");
        let in_session = [headers[0], headers[1], ("Mcp-Session-Id", session.as_str())];
        let initialized =
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string();
        request(address, "POST", "/mcp", &in_session, initialized.as_bytes()).await;
        let listed = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string();
        let reply = request(address, "POST", "/mcp", &in_session, listed.as_bytes()).await;
        let first = reply
            .body
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .map(str::trim);
        assert!(
            first.is_some_and(|data| data.starts_with('{')),
            "{}",
            reply.body
        );
    }

    #[tokio::test]
    async fn the_transport_checks_content_type_host_origin_and_size() {
        let (harness, _drivers) = started().await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
        let base = [
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        let wrong_type = [("Content-Type", "text/plain")];
        let reply = request(address, "POST", "/mcp", &wrong_type, body.as_bytes()).await;
        assert_eq!(
            (reply.status, reply.body.as_str()),
            (400, "Invalid Content-Type header")
        );
        let foreign_host = [base[0], base[1], ("Host", "evil.example:80")];
        let reply = request(address, "POST", "/mcp", &foreign_host, body.as_bytes()).await;
        assert_eq!(
            (reply.status, reply.body.as_str()),
            (421, "Invalid Host header")
        );
        let bare_host = [base[0], base[1], ("Host", "localhost")];
        assert_eq!(
            request(address, "POST", "/mcp", &bare_host, body.as_bytes())
                .await
                .status,
            421
        );
        let foreign_origin = [base[0], base[1], ("Origin", "https://evil.example")];
        let reply = request(address, "POST", "/mcp", &foreign_origin, body.as_bytes()).await;
        assert_eq!(
            (reply.status, reply.body.as_str()),
            (403, "Invalid Origin header")
        );
        let local_origin = [
            base[0],
            base[1],
            ("Origin", "http://localhost:3000"),
            ("Host", "localhost:8080"),
        ];
        assert_ne!(
            request(address, "POST", "/mcp", &local_origin, body.as_bytes())
                .await
                .status,
            403
        );
        let declared = (MAX_BODY_BYTES + 1).to_string();
        let too_big = [base[0], base[1], ("Content-Length", declared.as_str())];
        let reply = request(address, "POST", "/mcp", &too_big, b"").await;
        assert_eq!(
            (reply.status, reply.body.as_str()),
            (413, "Request body too large")
        );
    }

    #[tokio::test]
    async fn tasks_calls_work_without_the_mcp_name_header_and_report_task_fields_on_cancel() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let job_id = harness.submit("work").await;
        drivers.wait_calls(1).await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        // A tasks-capable client: the request meta names the extension.
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "wait", "arguments": {"job_ids": [job_id], "timeout_s": 5},
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {"extensions": {EXTENSION: {}}},
            "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "0"},
        }}});
        let headers = [
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "wait"),
        ];
        let created = request(
            address,
            "POST",
            "/mcp",
            &headers,
            body.to_string().as_bytes(),
        )
        .await;
        let task = rpc(&created)["result"].clone();
        assert_eq!(task["resultType"], json!("task"), "{}", created.body);
        let task_id = task["taskId"].as_str().unwrap().to_owned();
        let pending = post(address, "tasks/get", json!({"taskId": task_id}), &[]).await;
        assert_eq!(
            rpc(&pending)["result"]["status"],
            json!("working"),
            "{}",
            pending.body
        );
        let cancelled = post(address, "tasks/cancel", json!({"taskId": task_id}), &[]).await;
        let result = rpc(&cancelled)["result"].clone();
        assert_eq!(result["status"], json!("cancelled"), "{}", cancelled.body);
        assert_eq!(result["taskId"], json!(task_id));
        assert_eq!(result["ttlMs"], json!(7_200_000));
        let missing = post(address, "tasks/get", json!({"taskId": "missing"}), &[]).await;
        let error = rpc(&missing)["error"].clone();
        assert_eq!(
            (error["code"].clone(), error["message"].clone()),
            (json!(-32602), json!("Unknown task ID"))
        );
        let discover = post(address, "server/discover", json!({}), &[]).await;
        let found = rpc(&discover)["result"].clone();
        assert_eq!(
            found["supportedVersions"],
            json!(["2026-07-28"]),
            "{}",
            discover.body
        );
        assert!(found["capabilities"]["extensions"].get(EXTENSION).is_some());
        assert_eq!(found["instructions"], json!(INSTRUCTIONS));
    }

    #[test]
    fn bearer_and_loopback_helpers_follow_python() {
        assert!(
            is_loopback_host("127.0.0.1:8765")
                && is_loopback_host("[::1]:80")
                && is_loopback_host("LocalHost")
        );
        assert!(is_loopback_host("::1") && is_loopback_host("localhost:9"));
        assert!(
            !is_loopback_host("daemon.example")
                && !is_loopback_host("10.0.0.1:80")
                && !is_loopback_host("")
        );
        assert!(
            is_loopback_bind("127.0.0.1")
                && is_loopback_bind("[::1]")
                && is_loopback_bind("localhost")
        );
        assert!(!is_loopback_bind("0.0.0.0") && !is_loopback_bind("::"));
        assert_eq!(connect_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(connect_host("::"), "::1");
        assert_eq!(connect_host("10.1.1.1"), "10.1.1.1");
        assert!(
            matches_pattern("127.0.0.1:99", &ALLOWED_HOSTS)
                && !matches_pattern("127.0.0.1", &ALLOWED_HOSTS)
        );
    }

    #[test]
    fn an_idle_session_never_expires() {
        assert_eq!(session_manager().session_config.keep_alive, None);
    }

    #[test]
    fn the_instructions_and_tool_texts_keep_the_contract_limits() {
        assert!(!INSTRUCTIONS.is_empty() && INSTRUCTIONS.chars().count() <= 2048);
        for name in PYTHON_TOOLS {
            assert!(INSTRUCTIONS.contains(name), "{name}");
        }
        for removed in ["card_create", "card_move", "card_list"] {
            assert!(!INSTRUCTIONS.contains(removed), "{removed}");
        }
        for tool in tool_definitions() {
            let title = tool.title.as_deref().unwrap_or_default();
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(!title.is_empty(), "{}", tool.name);
            assert!(!description.is_empty(), "{}", tool.name);
            assert!(description.chars().count() <= 2048, "{}", tool.name);
            assert!(!description.contains("refract://"), "{}", tool.name);
        }
    }

    /// Each path to a `listChanged` or `subscribe` capability that is true.
    fn true_flags(value: &Value, path: &str) -> Vec<String> {
        match value {
            Value::Object(map) => map
                .iter()
                .flat_map(|(key, item)| true_flags(item, &format!("{path}.{key}")))
                .collect(),
            Value::Bool(true) if path.ends_with(".listChanged") || path.ends_with(".subscribe") => {
                vec![path.to_owned()]
            }
            _ => Vec::new(),
        }
    }

    #[tokio::test]
    async fn discover_offers_no_list_changes_and_no_subscription() {
        let (harness, _drivers) = started().await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        let discover = post(address, "server/discover", json!({}), &[]).await;
        let capabilities = rpc(&discover)["result"]["capabilities"].clone();
        assert!(capabilities["tools"].is_object(), "{}", discover.body);
        assert!(capabilities.get("resources").is_none(), "{}", discover.body);
        assert_eq!(true_flags(&capabilities, ""), Vec::<String>::new());
        let listen = post(
            address,
            "subscriptions/listen",
            json!({"notifications": {"toolsListChanged": true}}),
            &[],
        )
        .await;
        assert!(rpc(&listen).get("error").is_some(), "{}", listen.body);
    }

    #[tokio::test]
    async fn a_modern_wait_with_a_progress_token_streams_progress_before_its_result() {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let job_id = harness.submit("inspect").await;
        drivers.wait_calls(1).await;
        let address = serve_on_loopback(router_for(
            RefractServer::new(harness.runtime.clone()),
            McpAuth::default(),
            true,
        ))
        .await;
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "wait", "arguments": {"job_ids": [job_id], "timeout_s": 1},
        "_meta": {
            "progressToken": "p1",
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "0"},
        }}});
        let headers = [
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", "2026-07-28"),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "wait"),
        ];
        let reply = request(
            address,
            "POST",
            "/mcp",
            &headers,
            body.to_string().as_bytes(),
        )
        .await;
        let messages: Vec<Value> = reply
            .body
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str(data.trim()).ok())
            .collect();
        let progress: Vec<&Value> = messages
            .iter()
            .filter(|message| message["method"] == "notifications/progress")
            .collect();
        assert!(!progress.is_empty(), "{}", reply.body);
        for message in &progress {
            assert_eq!(message["params"]["progressToken"], "p1", "{}", reply.body);
        }
        let last = messages.last().unwrap();
        let text = last["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["job"]["state"], "running");
        let cancel = call_params("cancel", json!({"job_id": job_id}));
        let cancelled = rpc(&post(address, "tools/call", cancel, &[]).await);
        assert_ne!(cancelled["result"]["isError"], json!(true), "{cancelled}");
        harness.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn remote_mode_requires_the_bearer_token_for_a_client_that_is_not_loopback() {
        let (harness, _drivers) = started().await;
        let auth = McpAuth {
            enabled: false,
            token: "secret-token".into(),
            remote_access: true,
        };
        // Replace the address of the real loopback peer with a documentation address.
        let router = router_for(RefractServer::new(harness.runtime.clone()), auth, false).layer(
            middleware::from_fn(async |mut request: Request, next: Next| {
                let peer = SocketAddr::from(([203, 0, 113, 9], 50_000));
                request.extensions_mut().insert(ConnectInfo(peer));
                next.run(request).await
            }),
        );
        let address = serve_on_loopback(router).await;
        // A loopback Host shows that the client address alone asks for the bearer.
        for host in ["203.0.113.9:9350", "127.0.0.1:9350"] {
            for header in [None, Some("Bearer wrong-token"), Some("Basic dXNlcjpwYXNz")] {
                let mut extra = vec![("Host", host)];
                extra.extend(header.map(|value| ("Authorization", value)));
                let denied = post(address, "tools/list", json!({}), &extra).await;
                assert_eq!(denied.status, 401, "{host} {header:?}");
                assert_eq!(denied.header("www-authenticate"), Some("Bearer"));
            }
            let extra = [("Host", host), ("Authorization", "Bearer secret-token")];
            let allowed = post(address, "tools/list", json!({}), &extra).await;
            assert_eq!(allowed.status, 200, "{}", allowed.body);
            let tools = rpc(&allowed)["result"]["tools"].clone();
            assert_eq!(tools.as_array().unwrap().len(), 10);
        }
    }

    #[test]
    fn the_token_files_follow_python() {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join("home").join(MCP_TOKEN_FILE);
        let first = load_or_create_mcp_token(&token_file).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(
            std::fs::read_to_string(&token_file).unwrap(),
            format!("{first}\n")
        );
        assert_eq!(load_or_create_mcp_token(&token_file).unwrap(), first);
        std::fs::write(&token_file, "  \n").unwrap();
        let second = load_or_create_mcp_token(&token_file).unwrap();
        assert_ne!(second, first);
        assert_eq!(std::fs::read_to_string(&token_file).unwrap().trim(), second);

        let daemon_file = dir.path().join("daemon.json");
        let token = write_daemon_file(&daemon_file, "127.0.0.1", 8765, Some("m"), Some("a"));
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&daemon_file).unwrap()).unwrap();
        assert_eq!(written["token"], json!(token));
        assert_eq!(written["host"], json!("127.0.0.1"));
        assert_eq!(written["port"], json!(8765));
        assert_eq!(written["version"], json!(crate::VERSION));
        assert_eq!(written["pid"], json!(std::process::id()));
        assert_eq!(
            (written["mcp_token"].clone(), written["ask_token"].clone()),
            (json!("m"), json!("a"))
        );
        let keys: Vec<&String> = written.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "token",
                "host",
                "port",
                "version",
                "pid",
                "mcp_token",
                "ask_token"
            ]
        );
        remove_daemon_file(&daemon_file, "another token");
        assert!(daemon_file.exists());
        remove_daemon_file(&daemon_file, &token);
        assert!(!daemon_file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write_daemon_file(&daemon_file, "127.0.0.1", 8765, None, None);
            let mode = std::fs::metadata(&daemon_file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let absent = write_daemon_file(&dir.path().join("none"), "h", 1, None, None);
        assert_eq!(absent.len(), 64);
    }
}
