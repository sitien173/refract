//! Shared HTTP plumbing. It holds the dashboard state, the
//! response helpers, the loopback guard, the CSRF rules, and the body parser.
//!
//! The Python routes are Starlette `Route` objects. Here each route is an axum method router that runs the same guard
//! first (`dashboard_route` and `loopback_route`) and then the handler. A handler panic answers 500, as Starlette does.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequestParts, RawPathParams, Request};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::{MethodRouter, any};
use futures_util::{FutureExt, StreamExt};
use serde_json::{Map, Value, json};

use crate::api::http::repos::{RepoMap, RepoRefresher};
use crate::models::ApiError;
use crate::runtime::Runtime;
use crate::scheduling::updates::UpdateSource;
use crate::store::StoreError;

pub const DASHBOARD_HEADER: &str = "X-Refract-Dashboard";
pub const DASHBOARD_HEADER_VALUE: &str = "1";
pub const RUNTIME_INACTIVE: &str = "Refract runtime is not active";
pub const MALFORMED_BODY: &str = "Malformed request body";
pub const NOTHING_MODIFIED: &str = "Nothing was modified.";
const NO_JOB_CHANGED: &str = "No job was changed.";

pub const SESSION_COOKIE: &str = "refract_session";
pub const SESSION_MAX_AGE_S: f64 = 7.0 * 24.0 * 60.0 * 60.0;
/// The largest body that a dashboard route reads. The dashboard and the CLI never send a body near this size.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---- sessions ----------------------------------------------------------------------------------------------------

/// A constant-time comparison of two byte strings. It reads the longer length, so the length does not leak by time.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = u8::from(left.len() != right.len());
    for index in 0..left.len().max(right.len()) {
        difference |=
            left.get(index).copied().unwrap_or(0) ^ right.get(index).copied().unwrap_or(0);
    }
    difference == 0
}

fn monotonic_seconds() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A random URL-safe token of 43 characters, as Python `secrets.token_urlsafe(32)`.
fn token_urlsafe() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    let mut out = String::with_capacity(43);
    for chunk in bytes.chunks(3) {
        let mut group = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            group |= u32::from(*byte) << (16 - 8 * index);
        }
        let characters = chunk.len() + 1;
        for index in 0..characters {
            out.push(ALPHABET[((group >> (18 - 6 * index)) & 63) as usize] as char);
        }
    }
    out
}

/// In-memory dashboard login sessions that expire after `SESSION_MAX_AGE_S` seconds.
///
/// Session IDs are random and are compared in constant time. A restart ends every session.
pub struct SessionStore {
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    expires: Mutex<HashMap<String, f64>>,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::with_clock(monotonic_seconds)
    }
}

impl SessionStore {
    pub fn with_clock(clock: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            expires: Mutex::new(HashMap::new()),
        }
    }

    pub fn create(&self) -> String {
        let session_id = token_urlsafe();
        let mut expires = locked(&self.expires);
        self.purge(&mut expires);
        expires.insert(session_id.clone(), (self.clock)() + SESSION_MAX_AGE_S);
        session_id
    }

    pub fn valid(&self, session_id: Option<&str>) -> bool {
        let mut expires = locked(&self.expires);
        self.purge(&mut expires);
        Self::find(&expires, session_id).is_some()
    }

    pub fn revoke(&self, session_id: Option<&str>) {
        let mut expires = locked(&self.expires);
        if let Some(known) = Self::find(&expires, session_id) {
            expires.remove(&known);
        }
    }

    fn purge(&self, expires: &mut HashMap<String, f64>) {
        let now = (self.clock)();
        expires.retain(|_, until| *until > now);
    }

    fn find(expires: &HashMap<String, f64>, session_id: Option<&str>) -> Option<String> {
        let supplied = session_id.filter(|id| !id.is_empty())?.as_bytes();
        let mut found = None;
        for known in expires.keys() {
            if constant_time_eq(known.as_bytes(), supplied) {
                found = Some(known.clone());
            }
        }
        found
    }
}

// ---- quotas and updates -------------------------------------------------------------------------------------------

/// The quota monitor that the dashboard reads. `crate::quotas::QuotaMonitor` is the one of the daemon.
pub trait QuotaMonitor: Send + Sync {
    /// False when probes are off.
    fn probing_enabled(&self) -> bool;
    /// The normalized entry of `provider`. It can block, so the route calls it on a blocking thread.
    fn read(&self, provider: &str, force: bool) -> Value;
    /// Seconds that a reading stays fresh. The dashboard polls at this interval.
    fn ttl_s(&self) -> f64;
}

/// The providers of `refract.quotas.PROVIDERS`, each with its label.
pub const QUOTA_PROVIDERS: [(&str, &str); 3] = [
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
];

/// A monitor that never probes. Each entry has status `disabled` and the hint of Python for `REFRACT_QUOTA_PROBE=0`.
pub struct DisabledQuotas;

impl QuotaMonitor for DisabledQuotas {
    fn probing_enabled(&self) -> bool {
        false
    }

    fn read(&self, provider: &str, _force: bool) -> Value {
        let label = QUOTA_PROVIDERS
            .iter()
            .find(|(id, _)| *id == provider)
            .map_or("", |(_, label)| *label);
        json!({
            "id": provider,
            "label": label,
            "status": "disabled",
            "stale": false,
            "fetched_at": null,
            "hint": "Quota probes are off",
            "windows": [],
        })
    }

    fn ttl_s(&self) -> f64 {
        300.0
    }
}

/// An update source that never finds an update.
pub struct NoUpdates;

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

// ---- state -------------------------------------------------------------------------------------------------------

/// What the daemon sets on the state at startup. Every field has a default, as the Python dataclass has.
#[derive(Default)]
pub struct DashboardOptions {
    pub runtime: Option<Arc<Runtime>>,
    pub remote_access: bool,
    pub login_token: String,
    pub shutdown_token: String,
    pub ask_token: String,
    pub request_exit: Option<Arc<dyn Fn() + Send + Sync>>,
    pub quotas: Option<Arc<dyn QuotaMonitor>>,
    pub updates: Option<Arc<dyn UpdateSource>>,
}

/// The state that every dashboard route shares. It ports `DashboardState`.
pub struct StateInner {
    pub runtime: Option<Arc<Runtime>>,
    /// The number of calls of `signal_repo_refresh`, for a route test.
    #[cfg(test)]
    pub refresh_signals: std::sync::atomic::AtomicUsize,
    pub remote_access: AtomicBool,
    login_token: String,
    pub sessions: SessionStore,
    shutdown_token: String,
    ask_token: String,
    request_exit: Option<Arc<dyn Fn() + Send + Sync>>,
    pub repos: Arc<RepoMap>,
    repo_refresher: Mutex<Option<RepoRefresher>>,
    pub quotas: Arc<dyn QuotaMonitor>,
    pub updates: Arc<dyn UpdateSource>,
}

impl StateInner {
    pub fn login_token(&self) -> &str {
        &self.login_token
    }

    pub fn shutdown_token(&self) -> &str {
        &self.shutdown_token
    }

    pub fn ask_token(&self) -> &str {
        &self.ask_token
    }

    pub fn request_exit(&self) -> Option<&(dyn Fn() + Send + Sync)> {
        self.request_exit.as_deref()
    }

    pub fn remote_access(&self) -> bool {
        self.remote_access.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
pub struct DashboardState(Arc<StateInner>);

impl std::ops::Deref for DashboardState {
    type Target = StateInner;

    fn deref(&self) -> &StateInner {
        &self.0
    }
}

impl Default for DashboardState {
    fn default() -> Self {
        Self::new(DashboardOptions::default())
    }
}

impl DashboardState {
    pub fn new(options: DashboardOptions) -> Self {
        Self(Arc::new(StateInner {
            runtime: options.runtime,
            remote_access: AtomicBool::new(options.remote_access),
            login_token: options.login_token,
            sessions: SessionStore::default(),
            shutdown_token: options.shutdown_token,
            ask_token: options.ask_token,
            #[cfg(test)]
            refresh_signals: Default::default(),
            request_exit: options.request_exit,
            repos: Arc::new(RepoMap::default()),
            repo_refresher: Mutex::new(None),
            quotas: options.quotas.unwrap_or_else(|| Arc::new(DisabledQuotas)),
            updates: options.updates.unwrap_or_else(|| Arc::new(NoUpdates)),
        }))
    }

    /// The same state with a session store that uses `clock`, for a test that moves time.
    #[cfg(test)]
    pub fn with_session_clock(
        options: DashboardOptions,
        clock: impl Fn() -> f64 + Send + Sync + 'static,
    ) -> Self {
        let mut inner = Arc::into_inner(Self::new(options).0).expect("a new state has one owner");
        inner.sessions = SessionStore::with_clock(clock);
        Self(Arc::new(inner))
    }

    /// Wake the background repo refresher if active, without waiting.
    pub fn signal_repo_refresh(&self) {
        #[cfg(test)]
        self.refresh_signals.fetch_add(1, Ordering::SeqCst);
        if let Some(refresher) = locked(&self.repo_refresher).as_ref() {
            refresher.signal();
        }
    }

    /// Start the refresher of the repo map. A running refresher stays.
    pub fn start_repo_refresher(&self) {
        let Some(runtime) = self.runtime.clone() else {
            return;
        };
        let mut slot = locked(&self.repo_refresher);
        if slot.is_none() {
            *slot = Some(RepoRefresher::start(self.repos.clone(), runtime));
        }
    }

    pub fn stop_repo_refresher(&self) {
        if let Some(refresher) = locked(&self.repo_refresher).take() {
            refresher.stop();
        }
    }
}

// ---- responses ---------------------------------------------------------------------------------------------------

fn build(
    status: u16,
    body: Vec<u8>,
    content_type: Option<&'static str>,
    headers: &[(&str, String)],
) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(*name), HeaderValue::from_str(value)) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// A JSON response with no cache header. It ports `json_response`.
pub fn json_response(value: &Value, status: u16) -> Response {
    build(
        status,
        serde_json::to_vec(value).unwrap_or_default(),
        Some("application/json"),
        &[],
    )
}

/// The dashboard error body: `error`, `code`, `unchanged`, `recovery`.
pub fn error_body(message: &str, code: &str, unchanged: &str, recovery: &str) -> Value {
    json!({"error": message, "code": code, "unchanged": unchanged, "recovery": recovery})
}

/// An error response with no cache header. It ports `error`.
pub fn error(message: &str, status: u16, code: &str, unchanged: &str, recovery: &str) -> Response {
    json_response(&error_body(message, code, unchanged, recovery), status)
}

/// A JSON response with `Cache-Control: no-store`. It ports `api_json_response`.
pub fn api_json_response(data: &Value) -> Response {
    api_json_status(data, 200, &[])
}

pub fn api_json_status(data: &Value, status: u16, headers: &[(&str, String)]) -> Response {
    let mut all = vec![("cache-control", "no-store".to_owned())];
    all.extend(headers.iter().map(|(name, value)| (*name, value.clone())));
    build(
        status,
        serde_json::to_vec(data).unwrap_or_default(),
        Some("application/json"),
        &all,
    )
}

/// An error response with the default `unchanged` text of the job routes. It ports `api_error`.
pub fn api_error(message: &str, status: u16, code: &str) -> Response {
    api_error_full(message, status, code, NO_JOB_CHANGED, "", &[])
}

pub fn api_error_unchanged(message: &str, status: u16, code: &str, unchanged: &str) -> Response {
    api_error_full(message, status, code, unchanged, "", &[])
}

pub fn api_error_recovery(
    message: &str,
    status: u16,
    code: &str,
    unchanged: &str,
    recovery: &str,
) -> Response {
    api_error_full(message, status, code, unchanged, recovery, &[])
}

pub fn api_error_full(
    message: &str,
    status: u16,
    code: &str,
    unchanged: &str,
    recovery: &str,
    headers: &[(&str, String)],
) -> Response {
    api_json_status(
        &error_body(message, code, unchanged, recovery),
        status,
        headers,
    )
}

/// The response for an `OrchestrationError`. It ports `map_orchestration_error`.
pub fn map_orchestration_error(error: &ApiError) -> Response {
    let code = error.code.as_str();
    let status = match code {
        "unknown_job" => 404,
        "invalid_state" => 409,
        "targets_unavailable" => 503,
        _ => 400,
    };
    let mut headers = Vec::new();
    if let Some(seconds) = error.retry_after_s {
        headers.push(("retry-after", seconds.to_string()));
    }
    api_error_full(
        &error.message,
        status,
        code,
        NO_JOB_CHANGED,
        &error.next_action,
        &headers,
    )
}

/// Starlette answers an exception that no route handles with a plain 500.
pub fn internal_server_error() -> Response {
    build(
        500,
        b"Internal Server Error".to_vec(),
        Some("text/plain; charset=utf-8"),
        &[],
    )
}

/// The response for a store failure. An `OrchestrationError` of the store maps as in Python. Any other failure is a 500.
pub fn store_failure(error: &StoreError) -> Response {
    match error.api_error() {
        Some(api) => map_orchestration_error(api),
        None => {
            tracing::error!(event = "dashboard.store_failed", error = %error, "A dashboard route failed");
            internal_server_error()
        }
    }
}

pub fn runtime_error() -> Response {
    error(
        RUNTIME_INACTIVE,
        503,
        "runtime_unavailable",
        "No dashboard data was changed.",
        "Retry after the daemon has started.",
    )
}

/// The runtime, or the 503 answer of a daemon that has no active runtime. It ports `api_runtime`.
pub fn api_runtime(state: &DashboardState) -> Result<Arc<Runtime>, Response> {
    state.runtime.clone().ok_or_else(|| {
        api_error_recovery(
            RUNTIME_INACTIVE,
            503,
            "runtime_unavailable",
            NOTHING_MODIFIED,
            "Retry after the daemon has started.",
        )
    })
}

fn forbidden() -> Response {
    error(
        "Forbidden",
        403,
        "forbidden",
        "No configuration was changed.",
        "Use a loopback browser.",
    )
}

pub fn login_required() -> Response {
    api_error_recovery(
        "Login required",
        401,
        "login_required",
        NOTHING_MODIFIED,
        "Log in with the MCP token.",
    )
}

// ---- Python URL semantics ----------------------------------------------------------------------------------------

/// The host name and the port of a network location, as `urllib.parse.urlsplit` reads them. The name is lower case.
/// `Err` stands for the `ValueError` of Python for a bracket that does not match.
fn host_info(netloc: &str) -> Result<(Option<String>, Option<&str>), ()> {
    if netloc.contains('[') != netloc.contains(']') {
        return Err(());
    }
    let host_info = netloc.rsplit_once('@').map_or(netloc, |(_, rest)| rest);
    let (hostname, port) = if let Some((_, bracketed)) = host_info.split_once('[') {
        let (name, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
        (name, after.split_once(':').map_or("", |(_, port)| port))
    } else {
        host_info
            .split_once(':')
            .map_or((host_info, ""), |(name, port)| (name, port))
    };
    let hostname = if hostname.is_empty() {
        None
    } else {
        // Python keeps a zone after '%' as it is and lowers only the name.
        Some(match hostname.split_once('%') {
            Some((name, zone)) => format!("{}%{zone}", name.to_lowercase()),
            None => hostname.to_lowercase(),
        })
    };
    Ok((hostname, (!port.is_empty()).then_some(port)))
}

/// The port of a network location. `Err` is the `ValueError` of Python for a text that is not a port.
fn parse_port(port: Option<&str>) -> Result<Option<u16>, ()> {
    match port {
        None => Ok(None),
        Some(text) if text.bytes().all(|byte| byte.is_ascii_digit()) => text
            .parse::<u32>()
            .ok()
            .filter(|value| *value <= 65535)
            .map(|value| Some(value as u16))
            .ok_or(()),
        Some(_) => Err(()),
    }
}

/// True for a host text such as `127.0.0.1:8765`, `[::1]:80`, or `LocalHost`. It ports `is_loopback_host` with the
/// reading of Python: a bare IPv6 address without brackets has no host name, so it is not loopback.
pub fn is_loopback_host(value: &str) -> bool {
    let end = value.find(['/', '?', '#']).unwrap_or(value.len());
    let Ok((Some(hostname), _)) = host_info(&value[..end]) else {
        return false;
    };
    if hostname == "localhost" {
        return true;
    }
    let address = hostname
        .split_once('%')
        .map_or(hostname.as_str(), |(name, _)| name);
    address
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// The scheme and network location of an Origin value, as `urlsplit` reads it.
fn split_origin(origin: &str) -> (String, String) {
    let mut rest = origin;
    let mut scheme = String::new();
    if let Some(colon) = origin.find(':')
        && colon > 0
        && origin.as_bytes()[0].is_ascii_alphabetic()
        && origin[..colon]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        scheme = origin[..colon].to_lowercase();
        rest = &origin[colon + 1..];
    }
    let netloc = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            after[..end].to_owned()
        }
        None => String::new(),
    };
    (scheme, netloc)
}

// ---- the request -------------------------------------------------------------------------------------------------

/// One request, split into the parts that a route reads. The body is read at most once.
pub struct Req {
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    pub client: Option<IpAddr>,
    params: Vec<(String, String)>,
    body: Mutex<Option<Body>>,
}

impl Req {
    pub async fn from_request(request: Request) -> Self {
        let (mut parts, body) = request.into_parts();
        let client = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(address)| address.ip());
        let params = match RawPathParams::from_request_parts(&mut parts, &()).await {
            Ok(raw) => raw
                .iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            Err(_) => Vec::new(),
        };
        Self {
            method: parts.method,
            uri: parts.uri,
            headers: parts.headers,
            client,
            params,
            body: Mutex::new(Some(body)),
        }
    }

    /// A request for a test, with no connection.
    #[cfg(test)]
    pub fn for_test(
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        client: Option<IpAddr>,
        body: &[u8],
    ) -> Self {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::try_from(*name).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        Self {
            method,
            uri: uri.parse().unwrap(),
            headers: map,
            client,
            params: Vec::new(),
            body: Mutex::new(Some(Body::from(body.to_vec()))),
        }
    }

    pub fn path(&self) -> &str {
        self.uri.path()
    }

    /// A path parameter, percent-decoded. An absent name gives "".
    pub fn param(&self, name: &str) -> &str {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map_or("", |(_, value)| value.as_str())
    }

    /// The first value of a header, read as Latin-1 like Starlette.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).map(|value| {
            value
                .as_bytes()
                .iter()
                .map(|byte| char::from(*byte))
                .collect()
        })
    }

    /// Every value of a header.
    pub fn header_all(&self, name: &str) -> Vec<String> {
        self.headers
            .get_all(name)
            .iter()
            .map(|value| {
                value
                    .as_bytes()
                    .iter()
                    .map(|byte| char::from(*byte))
                    .collect()
            })
            .collect()
    }

    /// The query parameters. The last value of a repeated name wins, as in Starlette.
    pub fn query_pairs(&self) -> Vec<(String, String)> {
        serde_urlencoded::from_str::<Vec<(String, String)>>(self.uri.query().unwrap_or(""))
            .unwrap_or_default()
    }

    pub fn query(&self, name: &str) -> Option<String> {
        self.query_pairs()
            .into_iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// The value of a cookie.
    pub fn cookie(&self, name: &str) -> Option<String> {
        let header = self.header("cookie")?;
        header.split(';').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key.trim() == name).then(|| value.trim().trim_matches('"').to_owned())
        })
    }

    /// The scheme of the request. The daemon serves plain HTTP.
    pub fn scheme(&self) -> &'static str {
        "http"
    }

    /// The host name and the port of the request URL, which Starlette reads from the Host header.
    fn url_host(&self) -> (String, Option<u16>) {
        let host = self.header("host").unwrap_or_default();
        match host_info(&host) {
            Ok((name, port)) => (name.unwrap_or_default(), parse_port(port).unwrap_or(None)),
            Err(()) => (String::new(), None),
        }
    }

    pub fn is_loopback_client(&self) -> bool {
        self.client
            .is_some_and(|ip| ip.to_canonical().is_loopback())
    }

    /// True for a client that is not loopback while the daemon runs in remote mode.
    pub fn remote_client(&self, state: &DashboardState) -> bool {
        state.remote_access() && !self.is_loopback_client()
    }

    fn take_body(&mut self) -> Option<Body> {
        self.body
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Read the whole body once. A second call gets an empty body.
    pub async fn body_bytes(&mut self) -> Result<Bytes, BodyUnreadable> {
        match self.take_body() {
            Some(body) => axum::body::to_bytes(body, MAX_BODY_BYTES)
                .await
                .map_err(|_| BodyUnreadable),
            None => Ok(Bytes::new()),
        }
    }

    /// Read and discard up to `max` bytes of the body, without buffering it.
    ///
    /// If the server answers before it reads the body, the client gets a connection reset when its body arrives, and
    /// Windows then drops the 403 that the client has not read. The bound is deliberate: the dashboard and the CLI never
    /// send a body this large, so only an abnormal client can lose the reply, and a rejected request cannot make the
    /// daemon read an unbounded body.
    pub async fn drain_body(&mut self, max: usize) {
        let Some(body) = self.take_body() else {
            return;
        };
        let mut stream = body.into_data_stream();
        let mut drained = 0usize;
        // The 403 stays the result after any read error, for example a client that left.
        while let Some(Ok(chunk)) = stream.next().await {
            drained += chunk.len();
            if drained >= max {
                break;
            }
        }
    }
}

/// The body could not be read: it is too large or the client left.
#[derive(Debug)]
pub struct BodyUnreadable;

/// The most bytes that a rejected request has drained. It ports `MAX_CSRF_DRAIN_BYTES`.
pub const MAX_CSRF_DRAIN_BYTES: usize = 64 * 1024;

// ---- CSRF --------------------------------------------------------------------------------------------------------

fn csrf_rejected(message: &str) -> Response {
    api_error(message, 403, "csrf_rejected")
}

fn check_origin(
    state: &DashboardState,
    request: &Req,
    scheme: &str,
    netloc: &str,
    unchanged: Option<&str>,
) -> Option<Response> {
    let reject = |message: &str| {
        Some(match unchanged {
            Some(text) => api_error_unchanged(message, 403, "csrf_rejected", text),
            None => csrf_rejected(message),
        })
    };
    let (hostname, port) = host_info(netloc).unwrap_or((None, None));
    let Some(hostname) = hostname else {
        return reject("CSRF check failed: non-loopback Origin");
    };
    if !is_loopback_host(&hostname) && !request.remote_client(state) {
        return reject("CSRF check failed: non-loopback Origin");
    }
    if scheme != request.scheme() {
        return reject("CSRF check failed: scheme mismatch");
    }
    let (request_host, request_port) = request.url_host();
    if hostname != request_host {
        return reject("CSRF check failed: host mismatch");
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let Ok(origin_port) = parse_port(port) else {
        return reject("CSRF check failed: invalid Origin port");
    };
    let origin_port = origin_port
        .filter(|port| *port != 0)
        .unwrap_or(default_port);
    let request_port = request_port
        .filter(|port| *port != 0)
        .unwrap_or(default_port);
    if origin_port != request_port {
        return reject("CSRF check failed: port mismatch");
    }
    None
}

/// The CSRF rules of a state-changing route. It ports `check_csrf`.
pub fn check_csrf(state: &DashboardState, request: &Req) -> Option<Response> {
    let origin = request.header("origin").filter(|origin| !origin.is_empty());
    let Some(origin) = origin.filter(|origin| !origin.eq_ignore_ascii_case("null")) else {
        return Some(csrf_rejected("CSRF check failed: Origin header required"));
    };
    let (scheme, netloc) = split_origin(&origin);
    if let Some(rejection) = check_origin(state, request, &scheme, &netloc, None) {
        return Some(rejection);
    }
    if let Some(site) = request.header("sec-fetch-site")
        && !site.trim().eq_ignore_ascii_case("same-origin")
    {
        return Some(csrf_rejected(
            "CSRF check failed: Sec-Fetch-Site must be same-origin",
        ));
    }
    if request.header("x-refract-dashboard").as_deref() != Some(DASHBOARD_HEADER_VALUE) {
        return Some(csrf_rejected(
            "CSRF check failed: missing or invalid dashboard header",
        ));
    }
    let content_type = request.header("content-type").unwrap_or_default();
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if media_type != "application/json" {
        return Some(api_error(
            "Content-Type must be application/json",
            415,
            "unsupported_media_type",
        ));
    }
    None
}

/// The same-origin rule of a GET route that browsers call without the POST-only dashboard header.
///
/// A foreign or opaque Origin and any Sec-Fetch-Site other than same-origin are rejected. Requests that carry
/// neither header, such as non-browser clients, pass. It ports `check_same_origin_get`.
pub fn check_same_origin_get(state: &DashboardState, request: &Req) -> Option<Response> {
    if let Some(origin) = request.header("origin") {
        if origin.eq_ignore_ascii_case("null") {
            return Some(api_error_unchanged(
                "CSRF check failed: opaque Origin",
                403,
                "csrf_rejected",
                NOTHING_MODIFIED,
            ));
        }
        let (scheme, netloc) = split_origin(&origin);
        if let Some(rejection) =
            check_origin(state, request, &scheme, &netloc, Some(NO_JOB_CHANGED))
        {
            return Some(rejection);
        }
    }
    if let Some(site) = request.header("sec-fetch-site")
        && !site.trim().eq_ignore_ascii_case("same-origin")
    {
        return Some(api_error_unchanged(
            "CSRF check failed: Sec-Fetch-Site must be same-origin",
            403,
            "csrf_rejected",
            NOTHING_MODIFIED,
        ));
    }
    None
}

/// Read a JSON object body. An empty body is an empty object. It ports `parse_json_body`.
pub async fn parse_json_body(
    request: &mut Req,
    unchanged: &str,
) -> Result<Map<String, Value>, Response> {
    let invalid = |message: &str| api_error_unchanged(message, 400, "invalid_request", unchanged);
    let Ok(raw) = request.body_bytes().await else {
        return Err(invalid(MALFORMED_BODY));
    };
    if raw.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&raw) {
        Err(_) => Err(invalid("Malformed JSON body")),
        Ok(Value::Object(body)) => Ok(body),
        Ok(_) => Err(invalid("JSON body must be an object")),
    }
}

// ---- routes ------------------------------------------------------------------------------------------------------

pub type HandlerFuture = Pin<Box<dyn Future<Output = Response> + Send>>;
pub type Handler = Arc<dyn Fn(DashboardState, Req) -> HandlerFuture + Send + Sync>;

/// Wrap an async function as a `Handler`.
pub fn handler<F, Fut>(function: F) -> Handler
where
    F: Fn(DashboardState, Req) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    Arc::new(move |state, request| Box::pin(function(state, request)))
}

/// The answer for an unknown `/dashboard/api` path or an unsupported method on an API route. It ports `_api_fallback`.
pub fn api_fallback() -> Response {
    api_error_recovery(
        "Not found",
        404,
        "not_found",
        NOTHING_MODIFIED,
        "Check the API URL.",
    )
}

#[derive(Clone, Copy)]
enum Guard {
    /// `dashboard_route`: loopback clients, and in remote mode other clients with a session.
    Dashboard { session_required: bool },
    /// `loopback_route`: loopback clients on a loopback host only.
    Loopback,
}

fn check_guard(state: &DashboardState, guard: Guard, request: &Req) -> Option<Response> {
    let host = request.header("host").unwrap_or_default();
    match guard {
        Guard::Loopback => {
            (!request.is_loopback_client() || !is_loopback_host(&host)).then(forbidden)
        }
        Guard::Dashboard { session_required } => {
            if request.is_loopback_client() {
                return (!is_loopback_host(&host)).then(forbidden);
            }
            if !state.remote_access() {
                return Some(forbidden());
            }
            if session_required
                && !state
                    .sessions
                    .valid(request.cookie(SESSION_COOKIE).as_deref())
            {
                return Some(login_required());
            }
            None
        }
    }
}

fn select<'a>(routes: &'a [(&'static str, Handler)], method: &Method) -> Option<&'a Handler> {
    routes
        .iter()
        .find(|(name, _)| {
            *name == "*" || *name == method.as_str() || (*name == "GET" && method == Method::HEAD)
        })
        .map(|(_, handler)| handler)
}

async fn run_guarded(
    state: DashboardState,
    guard: Guard,
    routes: Arc<Vec<(&'static str, Handler)>>,
    request: Request,
) -> Response {
    let request = Req::from_request(request).await;
    let Some(handler) = select(&routes, &request.method) else {
        // Starlette falls through to the API fallback, which applies the same guard.
        if request.path().starts_with("/dashboard/api") {
            return check_guard(
                &state,
                Guard::Dashboard {
                    session_required: true,
                },
                &request,
            )
            .unwrap_or_else(api_fallback);
        }
        let allowed: Vec<&str> = routes.iter().map(|(name, _)| *name).collect();
        return build(
            405,
            b"Method Not Allowed".to_vec(),
            Some("text/plain; charset=utf-8"),
            &[("allow", allowed.join(", "))],
        );
    };
    if let Some(rejection) = check_guard(&state, guard, &request) {
        return rejection;
    }
    match AssertUnwindSafe(handler(state, request))
        .catch_unwind()
        .await
    {
        Ok(response) => response,
        Err(_) => {
            tracing::error!(
                event = "dashboard.route_panicked",
                "A dashboard route panicked"
            );
            internal_server_error()
        }
    }
}

/// Serve the handler of each method to loopback clients and, in remote mode, to other clients. A client that is not
/// loopback needs `[daemon].remote_access` and, unless `session_required` is false, a valid login session cookie. It ports
/// `dashboard_route`.
pub fn dashboard_route(
    state: &DashboardState,
    session_required: bool,
    routes: Vec<(&'static str, Handler)>,
) -> MethodRouter {
    let (state, routes) = (state.clone(), Arc::new(routes));
    any(move |request: Request| {
        run_guarded(
            state.clone(),
            Guard::Dashboard { session_required },
            routes.clone(),
            request,
        )
    })
}

/// Serve the handler of each method only to loopback clients that address a loopback host. The check blocks
/// DNS-rebinding pages, which reach the daemon from a loopback client but under a foreign Host header. It ports
/// `loopback_route`.
pub fn loopback_route(
    state: &DashboardState,
    routes: Vec<(&'static str, Handler)>,
) -> MethodRouter {
    let (state, routes) = (state.clone(), Arc::new(routes));
    any(move |request: Request| {
        run_guarded(state.clone(), Guard::Loopback, routes.clone(), request)
    })
}

#[cfg(test)]
pub(crate) mod test_util {
    //! Helpers of the dashboard tests: serve a router on a loopback port with a chosen client address, and read a response.

    use super::*;

    /// The status, the headers, and the body of a response.
    pub async fn read(response: Response) -> (u16, HeaderMap, String) {
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    pub async fn read_json(response: Response) -> (u16, Value) {
        let (status, _, body) = read(response).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// Serve `router` on a loopback port. With `client`, every request carries that client address, as if it came
    /// from another host.
    pub async fn serve_as(router: axum::Router, client: Option<IpAddr>) -> SocketAddr {
        let router = match client {
            Some(ip) => router.layer(axum::middleware::from_fn(
                move |mut request: Request, next: axum::middleware::Next| async move {
                    request
                        .extensions_mut()
                        .insert(ConnectInfo(SocketAddr::new(ip, 50000)));
                    next.run(request).await
                },
            )),
            None => router,
        };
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

    pub fn loopback_request(
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Req {
        Req::for_test(
            method,
            uri,
            headers,
            Some(IpAddr::from([127, 0, 0, 1])),
            body,
        )
    }

    pub fn remote_request(method: Method, uri: &str, headers: &[(&str, &str)], body: &[u8]) -> Req {
        Req::for_test(
            method,
            uri,
            headers,
            Some(IpAddr::from([192, 168, 1, 7])),
            body,
        )
    }

    pub fn remote_state() -> DashboardState {
        DashboardState::new(DashboardOptions {
            remote_access: true,
            login_token: "login-secret".to_owned(),
            ..DashboardOptions::default()
        })
    }

    /// The headers of a same-origin POST from the browser.
    pub const POST_HEADERS: [(&str, &str); 4] = [
        ("host", "127.0.0.1:8765"),
        ("origin", "http://127.0.0.1:8765"),
        ("x-refract-dashboard", "1"),
        ("content-type", "application/json"),
    ];
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::test_util::*;
    use super::*;

    fn state() -> DashboardState {
        DashboardState::default()
    }

    fn with_headers<'a>(
        base: &[(&'a str, &'a str)],
        change: (&'a str, Option<&'a str>),
    ) -> Vec<(&'a str, &'a str)> {
        let mut out: Vec<_> = base
            .iter()
            .filter(|(name, _)| *name != change.0)
            .copied()
            .collect();
        if let Some(value) = change.1 {
            out.push((change.0, value));
        }
        out
    }

    async fn csrf_message(headers: &[(&str, &str)]) -> Option<(u16, String)> {
        let request = loopback_request(Method::POST, "/dashboard/api/x", headers, b"");
        match check_csrf(&state(), &request) {
            Some(response) => {
                let (status, body) = read_json(response).await;
                Some((status, body["error"].as_str().unwrap().to_owned()))
            }
            None => None,
        }
    }

    #[test]
    fn a_session_lives_for_seven_days_on_the_fake_clock() {
        let now = Arc::new(AtomicU64::new(100));
        let clock = now.clone();
        let store = SessionStore::with_clock(move || clock.load(Ordering::SeqCst) as f64);
        let id = store.create();
        assert_eq!(id.len(), 43);
        assert!(store.valid(Some(&id)));
        now.store(100 + SESSION_MAX_AGE_S as u64 - 1, Ordering::SeqCst);
        assert!(store.valid(Some(&id)));
        now.store(100 + SESSION_MAX_AGE_S as u64, Ordering::SeqCst);
        assert!(!store.valid(Some(&id)));
    }

    #[test]
    fn a_session_check_rejects_an_unknown_empty_or_missing_id_and_revoke_ends_the_session() {
        let store = SessionStore::default();
        let id = store.create();
        assert_ne!(id, store.create());
        assert!(!store.valid(None));
        assert!(!store.valid(Some("")));
        assert!(!store.valid(Some("unknown")));
        assert!(!store.valid(Some(&id[..42])));
        store.revoke(Some("unknown"));
        assert!(store.valid(Some(&id)));
        store.revoke(Some(&id));
        assert!(!store.valid(Some(&id)));
    }

    #[test]
    fn token_urlsafe_has_43_url_safe_characters() {
        let token = token_urlsafe();
        assert_eq!(token.len(), 43);
        assert!(
            token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        );
        assert_ne!(token, token_urlsafe());
    }

    #[test]
    fn constant_time_eq_compares_content_and_length() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }

    #[test]
    fn is_loopback_host_follows_python_urlsplit() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:8765",
            "localhost",
            "LocalHost:80",
            "[::1]:80",
            "[::1]",
            "127.1.2.3",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "",
            "example.com",
            "192.168.1.5:80",
            "0.0.0.0",
            "::1",
            "[::1",
            "evil.com:80",
            "localhost.evil.com",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[tokio::test]
    async fn check_csrf_accepts_a_same_origin_json_post() {
        assert_eq!(csrf_message(&POST_HEADERS).await, None);
        let upper = with_headers(
            &POST_HEADERS,
            ("content-type", Some("Application/JSON; charset=utf-8")),
        );
        assert_eq!(csrf_message(&upper).await, None);
        let fetch = with_headers(&POST_HEADERS, ("sec-fetch-site", Some("same-origin")));
        assert_eq!(csrf_message(&fetch).await, None);
    }

    #[tokio::test]
    async fn check_csrf_rejects_each_broken_rule_with_its_message() {
        type Case<'a> = ((&'a str, Option<&'a str>), u16, &'a str);
        let cases: [Case; 9] = [
            (
                ("origin", None),
                403,
                "CSRF check failed: Origin header required",
            ),
            (
                ("origin", Some("null")),
                403,
                "CSRF check failed: Origin header required",
            ),
            (
                ("origin", Some("http://evil.example")),
                403,
                "CSRF check failed: non-loopback Origin",
            ),
            (
                ("origin", Some("https://127.0.0.1:8765")),
                403,
                "CSRF check failed: scheme mismatch",
            ),
            (
                ("origin", Some("http://localhost:8765")),
                403,
                "CSRF check failed: host mismatch",
            ),
            (
                ("origin", Some("http://127.0.0.1:9")),
                403,
                "CSRF check failed: port mismatch",
            ),
            (
                ("sec-fetch-site", Some("cross-site")),
                403,
                "CSRF check failed: Sec-Fetch-Site must be same-origin",
            ),
            (
                ("x-refract-dashboard", None),
                403,
                "CSRF check failed: missing or invalid dashboard header",
            ),
            (
                ("content-type", Some("text/plain")),
                415,
                "Content-Type must be application/json",
            ),
        ];
        for (change, status, message) in cases {
            let headers = with_headers(&POST_HEADERS, change);
            assert_eq!(
                csrf_message(&headers).await,
                Some((status, message.to_owned())),
                "{change:?}"
            );
        }
    }

    #[tokio::test]
    async fn check_csrf_allows_a_foreign_origin_only_from_a_remote_client() {
        let headers = [
            ("host", "daemon.example:8765"),
            ("origin", "http://daemon.example:8765"),
            ("x-refract-dashboard", "1"),
            ("content-type", "application/json"),
        ];
        let local = loopback_request(Method::POST, "/dashboard/api/x", &headers, b"");
        assert!(check_csrf(&remote_state(), &local).is_some());
        let remote = remote_request(Method::POST, "/dashboard/api/x", &headers, b"");
        assert!(check_csrf(&remote_state(), &remote).is_none());
        assert!(check_csrf(&state(), &remote).is_some());
    }

    #[tokio::test]
    async fn check_csrf_holds_a_remote_client_to_the_origin_of_its_request() {
        let state = remote_state();
        for (origin, accepted) in [
            ("http://203.0.113.9:8765", true),
            ("http://evil.example", false),
            ("http://203.0.113.9:9999", false),
            ("https://203.0.113.9:8765", false),
            ("http://203.0.113.10:8765", false),
        ] {
            let headers = [
                ("host", "203.0.113.9:8765"),
                ("origin", origin),
                ("x-refract-dashboard", "1"),
                ("content-type", "application/json"),
            ];
            let request = remote_request(Method::POST, "/x", &headers, b"{}");
            match check_csrf(&state, &request) {
                None => assert!(accepted, "{origin} was accepted"),
                Some(response) => {
                    assert!(!accepted, "{origin} was rejected");
                    let (status, body) = read_json(response).await;
                    assert_eq!(status, 403, "{origin}");
                    assert_eq!(body["code"], "csrf_rejected", "{origin}");
                }
            }
        }
    }

    #[tokio::test]
    async fn check_same_origin_get_rejects_a_foreign_origin_of_a_remote_client() {
        let headers = [
            ("host", "203.0.113.9:8765"),
            ("origin", "http://evil.example"),
        ];
        let request = remote_request(Method::GET, "/x", &headers, b"");
        let response = check_same_origin_get(&remote_state(), &request).expect("a rejection");
        let (status, body) = read_json(response).await;
        assert_eq!(status, 403);
        assert_eq!(body["code"], "csrf_rejected");
    }

    #[tokio::test]
    async fn check_same_origin_get_passes_without_headers_and_rejects_foreign_ones() {
        let get = |headers: &[(&str, &str)]| {
            loopback_request(Method::GET, "/dashboard/api/x", headers, b"")
        };
        let host = ("host", "127.0.0.1:8765");
        assert!(check_same_origin_get(&state(), &get(&[host])).is_none());
        assert!(
            check_same_origin_get(&state(), &get(&[host, ("origin", "http://127.0.0.1:8765")]))
                .is_none()
        );
        assert!(
            check_same_origin_get(&state(), &get(&[host, ("sec-fetch-site", "same-origin")]))
                .is_none()
        );
        for headers in [
            vec![host, ("origin", "null")],
            vec![host, ("origin", "http://evil.example")],
            vec![host, ("origin", "http://127.0.0.1:9")],
            vec![host, ("sec-fetch-site", "cross-site")],
        ] {
            let response = check_same_origin_get(&state(), &get(&headers)).expect("rejected");
            let (status, body) = read_json(response).await;
            assert_eq!(status, 403, "{headers:?}");
            assert_eq!(body["code"], "csrf_rejected");
            assert!(body["unchanged"].is_string());
        }
    }

    #[tokio::test]
    async fn parse_json_body_reads_an_object_and_rejects_the_rest() {
        let mut request = loopback_request(Method::POST, "/x", &[], br#"{"a": 1}"#);
        assert_eq!(parse_json_body(&mut request, "u").await.unwrap()["a"], 1);
        let mut request = loopback_request(Method::POST, "/x", &[], b"");
        assert!(parse_json_body(&mut request, "u").await.unwrap().is_empty());
        for (body, message) in [
            (&b"{bad"[..], "Malformed JSON body"),
            (b"[1]", "JSON body must be an object"),
            (b"\"text\"", "JSON body must be an object"),
        ] {
            let mut request = loopback_request(Method::POST, "/x", &[], body);
            let response = parse_json_body(&mut request, "unchanged text")
                .await
                .unwrap_err();
            let (status, value) = read_json(response).await;
            assert_eq!(status, 400);
            assert_eq!(value["error"], message);
            assert_eq!(value["code"], "invalid_request");
            assert_eq!(value["unchanged"], "unchanged text");
        }
    }

    #[tokio::test]
    async fn dashboard_route_guards_loopback_remote_and_session() {
        let ok = |_: DashboardState, _: Req| async { api_json_response(&json!({"ok": true})) };
        let route = |state: &DashboardState| {
            axum::Router::new().route(
                "/p",
                dashboard_route(state, true, vec![("GET", handler(ok))]),
            )
        };
        // A loopback client with a loopback Host passes. A foreign Host is refused.
        let state = state();
        let local = serve_as(route(&state), None).await;
        let reply = crate::api::mcp::app::test_http::request(local, "GET", "/p", &[], b"").await;
        assert_eq!(reply.status, 200);
        let reply = crate::api::mcp::app::test_http::request(
            local,
            "GET",
            "/p",
            &[("Host", "evil.example")],
            b"",
        )
        .await;
        assert_eq!(reply.status, 403);
        // A remote client is refused without remote access.
        let remote = serve_as(route(&state), Some(IpAddr::from([10, 0, 0, 9]))).await;
        let reply = crate::api::mcp::app::test_http::request(remote, "GET", "/p", &[], b"").await;
        assert_eq!(reply.status, 403);
        // With remote access it needs a session.
        let state = remote_state();
        let remote = serve_as(route(&state), Some(IpAddr::from([10, 0, 0, 9]))).await;
        let reply = crate::api::mcp::app::test_http::request(remote, "GET", "/p", &[], b"").await;
        assert_eq!(reply.status, 401);
        assert!(reply.body.contains("login_required"));
        let cookie = format!("{SESSION_COOKIE}={}", state.sessions.create());
        let reply = crate::api::mcp::app::test_http::request(
            remote,
            "GET",
            "/p",
            &[("Cookie", cookie.as_str())],
            b"",
        )
        .await;
        assert_eq!(reply.status, 200);
        // A method with no handler under a non-API path answers 405 with Allow.
        let reply = crate::api::mcp::app::test_http::request(
            remote,
            "POST",
            "/p",
            &[("Cookie", cookie.as_str())],
            b"",
        )
        .await;
        assert_eq!(reply.status, 405);
        assert_eq!(reply.header("allow"), Some("GET"));
    }

    #[tokio::test]
    async fn a_panicking_handler_answers_500() {
        let boom = |_: DashboardState, _: Req| async { panic!("boom") };
        let router = axum::Router::new().route(
            "/p",
            dashboard_route(&state(), true, vec![("GET", handler(boom))]),
        );
        let address = serve_as(router, None).await;
        let reply = crate::api::mcp::app::test_http::request(address, "GET", "/p", &[], b"").await;
        assert_eq!(reply.status, 500);
        assert_eq!(reply.body, "Internal Server Error");
    }

    #[tokio::test]
    async fn drain_body_reads_a_bounded_amount() {
        let mut request = loopback_request(Method::POST, "/x", &[], &vec![b'x'; 200_000]);
        request.drain_body(MAX_CSRF_DRAIN_BYTES).await;
        assert!(request.body_bytes().await.unwrap().is_empty());
    }
}
