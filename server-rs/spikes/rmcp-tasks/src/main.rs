//! Spike server: rmcp streamable HTTP at /mcp with one tool, `wait`, that can return a task
//! through the `io.modelcontextprotocol/tasks` extension. It mirrors the wire behavior of
//! `server/src/refract/api/mcp/app.py` and `tasks.py` against an in-memory fake job table.
//!
//! Fake job IDs select behavior:
//!   ready-*  terminal job: `wait` returns a complete result at once
//!   slow-*   job that finishes about 2 seconds after the task is created
//!   fail-*   job whose task fails with a -32603 payload on the first poll
//!   crash-*  handler returns a JSON-RPC -32603 error
//!   heartbeat-*  handler sends 3 progress notifications 200 ms apart, then returns a complete result
//!   other    unknown job: `wait` returns an isError result

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::Response,
    Router,
};
use rmcp::{
    model::*,
    service::{RequestContext, RoleServer},
    task_manager::current_timestamp,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData as McpError, ServerHandler,
};
use serde_json::{json, Value};

const TTL_MS: u64 = 7_200_000;
const POLL_MS: u64 = 10_000;
const SLOW_MS: u64 = 2_000;
const INSTRUCTIONS: &str = "Cycle: list(path), then submit(path, agent, prompt), then wait(job_ids), then read result.";

struct StoredTask {
    ids: Vec<String>,
    created: String,
    updated: String,
    created_at: Instant,
    status: TaskStatus,
    result: Option<JsonObject>,
    error: Option<JsonObject>,
}

type Store = Arc<Mutex<HashMap<String, StoredTask>>>;

#[derive(Clone)]
struct Spike {
    tasks: Store,
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

fn error_result(code: &str, message: &str) -> CallToolResult {
    let text = json!({"code": code, "message": message, "next_action": "Correct the call and try again."}).to_string();
    CallToolResult::error(vec![ContentBlock::text(text)])
}

fn complete_result(payload: &Value) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(payload.to_string())]);
    result.structured_content = Some(payload.clone());
    result
}

fn ready_payload(ids: &[String]) -> Value {
    json!({"job": {"id": ids[0], "state": "completed"}, "result": "done"})
}

fn state_of(id: &str) -> &'static str {
    if id.starts_with("ready-") {
        "ready"
    } else if id.starts_with("slow-") {
        "slow"
    } else if id.starts_with("fail-") {
        "fail"
    } else if id.starts_with("crash-") {
        "crash"
    } else if id.starts_with("heartbeat-") {
        "heartbeat"
    } else {
        "unknown"
    }
}

fn task_wire(task_id: &str, task: &StoredTask) -> Task {
    Task::new(task_id, task.status, task.created.clone(), task.updated.clone())
        .with_ttl_ms(TTL_MS)
        .with_poll_interval_ms(POLL_MS)
}

impl Spike {
    /// Mirrors `WaitTasks.intercept_tool_call`: returns None when the call is not task-eligible.
    fn parse_wait(arguments: &JsonObject) -> Option<(Vec<String>, i64)> {
        if arguments.keys().any(|key| key != "job_ids" && key != "timeout_s") {
            return None;
        }
        let ids = arguments.get("job_ids")?.as_array()?;
        let ids: Option<Vec<String>> = ids.iter().map(|v| v.as_str().map(str::to_owned)).collect();
        let ids = ids?;
        if ids.is_empty() || ids.len() > 16 {
            return None;
        }
        let timeout = match arguments.get("timeout_s") {
            None => 3600,
            Some(value) => value.as_i64().filter(|_| !value.is_f64())?,
        };
        if !(0..=3600).contains(&timeout) {
            return None;
        }
        Some((ids, timeout))
    }
}

impl ServerHandler for Spike {
    fn get_info(&self) -> ServerConfig {
        // Python: MCPServer("refract", title="Refract job queue", version=package_version("refract")).
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_tasks().build())
            .with_server_info(Implementation::new("refract", "0.0.0").with_title("Refract job queue"))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let schema = object(json!({
            "type": "object",
            "properties": {
                "job_ids": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 16,
                            "description": "1 to 16 distinct job IDs returned by submit."},
                "timeout_s": {"type": "integer", "minimum": 0, "maximum": 3600, "default": 3600,
                              "description": "Wait duration in seconds; zero reads immediately."}
            },
            "required": ["job_ids"]
        }));
        let tool = Tool::new("wait", "Wait until one of 1 to 16 jobs finishes or asks a question.", Arc::new(schema));
        // Python: cache_hints={"tools/list": CacheHint(ttl_ms=300_000)} with the default scope "private".
        Ok(ListToolsResult::with_all_items(vec![tool])
            .with_ttl_ms(300_000)
            .with_cache_scope(CacheScope::Private))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if request.name != "wait" {
            return Ok(error_result("invalid_request", "The requested tool is not available.").into());
        }
        let arguments = request.arguments.clone().unwrap_or_default();
        let Some((ids, timeout)) = Spike::parse_wait(&arguments) else {
            // Python boundary: invalid arguments become an isError result, never a JSON-RPC error.
            return Ok(error_result("invalid_request", "Tool arguments are invalid.").into());
        };
        if ids.iter().any(|id| state_of(id) == "crash") {
            return Err(McpError::internal_error("spike handler crash", None));
        }
        if ids.iter().any(|id| state_of(id) == "unknown") {
            return Ok(error_result("not_found", "Unknown job ID.").into());
        }
        if ids.iter().any(|id| state_of(id) == "heartbeat") {
            // Python: _wait_with_progress sends ctx.report_progress heartbeats while a wait runs.
            if let Some(token) = context.meta.get_progress_token() {
                for step in 1..=3 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let _ = context
                        .peer
                        .notify_progress(
                            ProgressNotificationParam::new(token.clone(), f64::from(step))
                                .with_total(3.0)
                                .with_message("waiting"),
                        )
                        .await;
                }
            }
            return Ok(complete_result(&ready_payload(&ids)).into());
        }
        if ids.iter().any(|id| state_of(id) == "ready") {
            return Ok(complete_result(&ready_payload(&ids)).into());
        }
        let declared = context.client_capabilities().is_some_and(|caps| caps.supports_tasks());
        if !declared || timeout == 0 {
            let payload = json!({"job": {"id": ids[0], "state": "running"}});
            return Ok(complete_result(&payload).into());
        }
        let task_id = format!("wait-{}", uuid::Uuid::new_v4().simple());
        let now = current_timestamp();
        let stored = StoredTask {
            ids,
            created: now.clone(),
            updated: now,
            created_at: Instant::now(),
            status: TaskStatus::Working,
            result: None,
            error: None,
        };
        let seed = task_wire(&task_id, &stored);
        self.tasks.lock().unwrap().insert(task_id, stored);
        Ok(CallToolResponse::Task(CreateTaskResult::new(seed)))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        let mut tasks = self.tasks.lock().unwrap();
        let Some(task) = tasks.get_mut(&request.task_id) else {
            return Err(McpError::invalid_params("Unknown task ID", None));
        };
        let mut message = None;
        if task.status == TaskStatus::Working {
            if task.ids.iter().any(|id| state_of(id) == "fail") {
                task.status = TaskStatus::Failed;
                task.error = Some(object(json!({"code": -32603, "message": "Failed to render task result", "data": null})));
            } else if task.created_at.elapsed() >= Duration::from_millis(SLOW_MS) {
                let payload = ready_payload(&task.ids);
                task.status = TaskStatus::Completed;
                task.result = Some(object(json!({
                    "resultType": "complete",
                    "content": [{"type": "text", "text": payload.to_string()}],
                    "structuredContent": payload,
                    "isError": false
                })));
            } else {
                message = Some("running: {}".to_owned());
            }
            if task.status != TaskStatus::Working {
                task.updated = current_timestamp();
            }
        }
        let mut wire = task_wire(&request.task_id, task);
        if let Some(message) = message {
            wire = wire.with_status_message(message);
        }
        let payload = match task.status {
            TaskStatus::Completed => TaskPayload::Completed { result: task.result.clone().unwrap_or_default() },
            TaskStatus::Failed => TaskPayload::Failed { error: task.error.clone().unwrap_or_default() },
            TaskStatus::Cancelled => TaskPayload::Cancelled,
            _ => TaskPayload::Working,
        };
        Ok(GetTaskResult::new(DetailedTask::new(wire, payload)))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        if !self.tasks.lock().unwrap().contains_key(&request.task_id) {
            return Err(McpError::invalid_params("Unknown task ID", None));
        }
        Ok(())
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let mut tasks = self.tasks.lock().unwrap();
        let Some(task) = tasks.get_mut(&request.task_id) else {
            return Err(McpError::invalid_params("Unknown task ID", None));
        };
        if task.status == TaskStatus::Working {
            task.status = TaskStatus::Cancelled;
            task.updated = current_timestamp();
        }
        Ok(())
    }
}

/// The fields a Python `tasks/cancel` result carries next to resultType.
fn task_fields(store: &Store, task_id: &str) -> Option<JsonObject> {
    let tasks = store.lock().unwrap();
    let task = tasks.get(task_id)?;
    Some(object(json!({
        "taskId": task_id,
        "status": task.status,
        "createdAt": task.created,
        "lastUpdatedAt": task.updated,
        "ttlMs": TTL_MS,
        "pollIntervalMs": POLL_MS
    })))
}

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

/// Python lists only the 2026-07-28 revision in server/discover and in -32022 data.supported.
/// rmcp lists every revision it serves. Handshake-era revisions stay reachable through initialize.
fn modern_only(versions: &mut Value) {
    if let Some(list) = versions.as_array_mut() {
        list.retain(|v| v.as_str().is_some_and(|s| s >= "2026-07-28"));
    }
}

enum Rewrite {
    None,
    Cancel(String),
    Discover,
}

const MAX_BODY: usize = 4 * 1024 * 1024;

/// Compatibility shim in front of rmcp. Each part closes one difference from the Python server that
/// probe.py found. Set SPIKE_COMPAT=off to run the server without it.
///   1. A 2026-07-28 tasks/get, tasks/update or tasks/cancel without Mcp-Name gets Mcp-Name = params.taskId.
///      rmcp answers -32020 without it. Python never requires it.
///   2. A tasks/* request without the tasks capability in _meta gets that capability added. rmcp answers -32021
///      for it. Python serves the call (an unknown task ID answers -32602).
///   3. A tasks/cancel result carries the task fields (taskId, status, ...). rmcp sends an empty ack.
///   4. server/discover and -32022 list only 2026-07-28, as Python does.
///   5. DELETE of a session answers 200. rmcp answers 202 and the Python client logs a warning for it.
async fn compat(State(store): State<Store>, request: Request, next: Next) -> Response {
    let (mut parts, mut body) = request.into_parts();
    let delete = parts.method == Method::DELETE;
    let mut rewrite = Rewrite::None;
    let modern = parts.headers.get("mcp-protocol-version").is_some_and(|v| v == "2026-07-28");
    if parts.method == Method::POST && modern {
        let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
            Ok(bytes) => bytes,
            Err(_) => {
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
                return response;
            }
        };
        let mut out = bytes.clone();
        if let Ok(mut message) = serde_json::from_slice::<Value>(&bytes) {
            let method = message["method"].as_str().unwrap_or("").to_owned();
            if method == "server/discover" {
                rewrite = Rewrite::Discover;
            }
            if matches!(method.as_str(), "tasks/get" | "tasks/update" | "tasks/cancel") {
                if let Some(task_id) = message["params"]["taskId"].as_str().map(str::to_owned) {
                    if !parts.headers.contains_key("mcp-name") {
                        if let Ok(value) = HeaderValue::from_str(&task_id) {
                            parts.headers.insert(HeaderName::from_static("mcp-name"), value);
                        }
                    }
                    if method == "tasks/cancel" {
                        rewrite = Rewrite::Cancel(task_id);
                    }
                }
                if let Some(meta) = message["params"]["_meta"].as_object_mut() {
                    if let Some(caps) = meta
                        .entry("io.modelcontextprotocol/clientCapabilities")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                    {
                        let extensions = caps.entry("extensions").or_insert_with(|| json!({}));
                        if let Some(extensions) = extensions.as_object_mut() {
                            extensions.entry(TASKS_EXTENSION_ID).or_insert_with(|| json!({}));
                        }
                    }
                    out = serde_json::to_vec(&message).map(Into::into).unwrap_or(bytes);
                }
            }
        }
        body = Body::from(out);
    }
    let mut response = next.run(Request::from_parts(parts, body)).await;
    if delete && response.status() == StatusCode::ACCEPTED {
        *response.status_mut() = StatusCode::OK;
    }
    let ctype = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let sse = ctype.starts_with("text/event-stream");
    let json_error = response.status() == StatusCode::BAD_REQUEST && ctype.starts_with("application/json");
    // Only short responses are buffered: a discover or cancel answer, or a JSON 400. A streaming tools/call is not.
    let buffered: Option<Box<dyn Fn(&mut Value) + Send>> = match rewrite {
        Rewrite::Cancel(id) if response.status() == StatusCode::OK => task_fields(&store, &id).map(|fields| {
            Box::new(move |message: &mut Value| {
                if let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) {
                    result.extend(fields.clone());
                }
            }) as Box<dyn Fn(&mut Value) + Send>
        }),
        Rewrite::Discover if response.status() == StatusCode::OK => Some(Box::new(|message: &mut Value| {
            if let Some(versions) = message.pointer_mut("/result/supportedVersions") {
                modern_only(versions);
            }
        })),
        _ if json_error => Some(Box::new(|message: &mut Value| {
            if message.pointer("/error/code") == Some(&json!(-32022)) {
                if let Some(supported) = message.pointer_mut("/error/data/supported") {
                    modern_only(supported);
                }
            }
        })),
        _ => None,
    };
    if let Some(patch) = buffered {
        let (mut head, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, MAX_BODY).await.unwrap_or_default();
        let text = map_messages(&String::from_utf8_lossy(&bytes), sse, patch.as_ref());
        head.headers.remove(header::CONTENT_LENGTH);
        response = Response::from_parts(head, Body::from(text));
    }
    response
}

/// Mirrors `_McpBearerAuth`: exactly one Authorization header, scheme "bearer" in any case, constant-time compare.
fn authorized(request: &Request, expected: &str) -> bool {
    let values: Vec<_> = request.headers().get_all(header::AUTHORIZATION).iter().collect();
    if values.len() != 1 {
        return false;
    }
    let Ok(text) = values[0].to_str() else { return false };
    let Some((scheme, supplied)) = text.split_once(' ') else { return false };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let (a, b) = (supplied.as_bytes(), expected.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for index in 0..a.len().max(b.len()) {
        diff |= a.get(index).copied().unwrap_or(0) ^ b.get(index).copied().unwrap_or(0);
    }
    diff == 0
}

async fn bearer(State(token): State<Arc<String>>, request: Request, next: Next) -> Response {
    if !token.is_empty() && !authorized(&request, &token) {
        // Read the request body before answering. A reply sent while the client is still writing makes the
        // connection reset on Windows (probe: 26 of 30 aborted connections with a 3 MB body); uvicorn drains it.
        let _ = axum::body::to_bytes(request.into_body(), MAX_BODY).await;
        let mut response = Response::new(Body::from(r#"{"error":"Unauthorized"}"#));
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    next.run(request).await
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("SPIKE_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(18765);
    let token = Arc::new(std::env::var("SPIKE_MCP_TOKEN").unwrap_or_default());
    let tasks: Store = Arc::default();
    let compat_on = std::env::var("SPIKE_COMPAT").map(|v| v != "off").unwrap_or(true);
    let shim_store = tasks.clone();
    // legacy_session_mode keeps stateful sessions with SSE responses for handshake-era versions.
    // json_response only changes 2026-07-28 requests, which Python answers with JSON unless the handler streams.
    let config = StreamableHttpServerConfig::default().with_legacy_session_mode(true).with_json_response(true);
    // Python: session_idle_timeout=None, so a session lives until the client deletes it. rmcp closes an idle
    // session after 5 minutes unless keep_alive is None. SPIKE_KEEP_ALIVE_S=<n> restores a timeout for the probe.
    let mut manager = LocalSessionManager::default();
    manager.session_config.keep_alive = std::env::var("SPIKE_KEEP_ALIVE_S")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs);
    let service = StreamableHttpService::new(
        move || Ok(Spike { tasks: tasks.clone() }),
        Arc::new(manager),
        config,
    );
    let mut app = Router::new().nest_service("/mcp", service);
    if compat_on {
        app = app.layer(middleware::from_fn_with_state(shim_store, compat));
    }
    // The bearer layer is added last, so it runs first.
    let app = app.layer(middleware::from_fn_with_state(token, bearer));
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(address).await.expect("bind");
    println!("spike listening on http://{address}/mcp (compat shim {})", if compat_on { "on" } else { "off" });
    axum::serve(listener, app)
        .with_graceful_shutdown(async { let _ = tokio::signal::ctrl_c().await; })
        .await
        .expect("serve");
}
