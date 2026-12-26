//! Probe provider quotas from local CLI logins and cache normalized readings.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::api::http::common::{QUOTA_PROVIDERS, QuotaMonitor as QuotaSource};
use crate::config::load::expand_user;
use crate::runner::agy_catalog::{CommandError, run_agy_command};
use crate::runner::parse_iso_micros;
use crate::scheduling::asks::{Clock, monotonic_clock};

pub const PROVIDERS: [&str; 3] = ["claude", "codex", "antigravity"];
pub const CACHE_TTL_S: f64 = 300.0;
pub const REFRESH_MIN_INTERVAL_S: f64 = 10.0;
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(5);
pub const AGY_USAGE_TIMEOUT: Duration = Duration::from_secs(20);
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;

const DISABLED_HINT: &str = "Quota probes are off";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
/// Antigravity sends this moment for a bucket that has no reset time.
const EPOCH_RESET_SENTINEL_MICROS: i128 = 1_000_000;
const NOT_LOGGED_IN_MARKER: &str = "not logged in";

static HOURS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)\s*h$").unwrap());
static MINUTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)\s*m$").unwrap());

#[derive(Clone, Debug, PartialEq)]
struct Window {
    id: String,
    label: String,
    used_percent: f64,
    window_minutes: Option<i64>,
    resets_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    provider: &'static str,
    status: &'static str,
    stale: bool,
    fetched_at: Option<String>,
    hint: Option<String>,
    windows: Vec<Window>,
}

impl Entry {
    fn new(provider: &'static str, status: &'static str, hint: Option<String>) -> Self {
        Self {
            provider,
            status,
            stale: false,
            fetched_at: None,
            hint,
            windows: Vec::new(),
        }
    }

    fn to_value(&self) -> Value {
        let label = QUOTA_PROVIDERS
            .iter()
            .find(|(id, _)| *id == self.provider)
            .map_or("", |(_, label)| *label);
        let windows: Vec<Value> = self
            .windows
            .iter()
            .map(|window| {
                json!({
                    "id": window.id,
                    "label": window.label,
                    "used_percent": window.used_percent,
                    "window_minutes": window.window_minutes,
                    "resets_at": window.resets_at,
                })
            })
            .collect();
        json!({
            "id": self.provider,
            "label": label,
            "status": self.status,
            "stale": self.stale,
            "fetched_at": self.fetched_at,
            "hint": self.hint,
            "windows": windows,
        })
    }
}

/// A probe failure with a safe, fixed status and hint.
#[derive(Debug, PartialEq)]
struct ProbeFailure {
    status: &'static str,
    hint: String,
}

fn failure(status: &'static str, hint: impl Into<String>) -> ProbeFailure {
    ProbeFailure {
        status,
        hint: hint.into(),
    }
}

fn invalid_response() -> ProbeFailure {
    failure("error", "invalid response")
}

/// One GET request of a probe. It has no `Debug`, because its headers hold a login token.
struct ProbeRequest {
    url: &'static str,
    headers: Vec<(&'static str, String)>,
}

/// Why a probe request got no body. None of them carries text of the transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FetchError {
    Status(u16),
    Timeout,
    Network,
}

type AgyResult = Result<Option<(i32, String, String)>, CommandError>;
type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Fetch = Arc<dyn Fn(&ProbeRequest) -> Result<Vec<u8>, FetchError> + Send + Sync>;

/// What a probe reads from the machine. A test replaces each part.
#[derive(Clone)]
struct Probes {
    env: Env,
    home: Arc<dyn Fn() -> PathBuf + Send + Sync>,
    fetch: Fetch,
    agy: Arc<dyn Fn() -> AgyResult + Send + Sync>,
    macos: bool,
}

impl Default for Probes {
    fn default() -> Self {
        Self {
            env: Arc::new(|name| std::env::var(name).ok()),
            home: Arc::new(|| expand_user(std::path::Path::new("~"))),
            fetch: Arc::new(fetch),
            agy: Arc::new(|| agy_usage(run_agy_command)),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// Ask `run` for the usage report of `agy`.
fn agy_usage<T>(run: impl FnOnce(&[&str], Duration) -> T) -> T {
    run(&["usage", "--json"], AGY_USAGE_TIMEOUT)
}

/// False when `REFRACT_QUOTA_PROBE=0`, otherwise true.
pub fn probing_enabled() -> bool {
    enabled(std::env::var("REFRACT_QUOTA_PROBE").ok())
}

fn enabled(value: Option<String>) -> bool {
    value.is_none_or(|value| value.trim() != "0")
}

fn user_agent() -> String {
    format!("refract/{}", crate::VERSION)
}

/// Send a probe request. It follows no redirect, so a login token never goes to another host.
fn fetch(request: &ProbeRequest) -> Result<Vec<u8>, FetchError> {
    let error = |error: reqwest::Error| {
        if error.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::Network
        }
    };
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REMOTE_TIMEOUT)
        .build()
        .map_err(error)?;
    let mut builder = client.get(request.url);
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    let response = builder.send().map_err(error)?;
    if !response.status().is_success() {
        return Err(FetchError::Status(response.status().as_u16()));
    }
    let mut body = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::TimedOut => FetchError::Timeout,
            _ => FetchError::Network,
        })?;
    Ok(body)
}

fn utc_now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn finite_float(value: Option<&Value>) -> Option<f64> {
    let parsed = match value? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    parsed.is_finite().then_some(parsed)
}

/// Python `int(value)` of a JSON number or text. A bool, a value that is not finite, and other text give None.
fn whole_number(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| {
            let value = number.as_f64()?.trunc();
            (value.abs() < 9.0e18).then_some(value as i64)
        }),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// A Unix time in seconds as ISO 8601 text in UTC.
fn epoch_to_iso(value: Option<&Value>) -> Option<String> {
    use chrono::Datelike;
    let moment = chrono::DateTime::from_timestamp(whole_number(value)?, 0)?;
    (1..=9999)
        .contains(&moment.year())
        .then(|| moment.format("%Y-%m-%dT%H:%M:%S+00:00").to_string())
}

/// The minutes of an Antigravity window label such as `5h` or `weekly`.
fn window_to_minutes(window: Option<&str>) -> Option<i64> {
    let normalized = window?.trim().to_lowercase();
    match normalized.as_str() {
        "weekly" => return Some(7 * 24 * 60),
        "daily" => return Some(24 * 60),
        "monthly" => return Some(30 * 24 * 60),
        _ => {}
    }
    let number = |pattern: &Regex| pattern.captures(&normalized)?[1].parse::<i64>().ok();
    number(&HOURS)
        .and_then(|hours| hours.checked_mul(60))
        .or_else(|| number(&MINUTES))
}

/// Read JSON as Python does. Python also accepts `NaN`, `Infinity`, and `-Infinity`. The probes treat each of them
/// as a missing value, so they become null.
fn parse_json(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text;
    let mut quoted = false;
    while let Some(current) = rest.chars().next() {
        if quoted && current == '\\' {
            let end = rest.char_indices().nth(2).map_or(rest.len(), |(at, _)| at);
            cleaned.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if current == '"' {
            quoted = !quoted;
        } else if !quoted
            && let Some(word) = ["-Infinity", "Infinity", "NaN"]
                .into_iter()
                .find(|word| rest.starts_with(word))
        {
            cleaned.push_str("null");
            rest = &rest[word.len()..];
            continue;
        }
        cleaned.push(current);
        rest = &rest[current.len_utf8()..];
    }
    serde_json::from_str(&cleaned).ok()
}

fn object(value: Option<&Value>) -> Result<&Map<String, Value>, ProbeFailure> {
    value
        .and_then(Value::as_object)
        .ok_or_else(invalid_response)
}

fn parse_claude_usage(data: &Map<String, Value>) -> Vec<Window> {
    let mut windows = Vec::new();
    for (key, value) in data {
        let Some(bucket) = value.as_object() else {
            continue;
        };
        let Some(used) = finite_float(bucket.get("utilization")) else {
            continue;
        };
        let (label, window_minutes) = match key.as_str() {
            "five_hour" => ("5h", Some(300)),
            "seven_day" => ("weekly", Some(10080)),
            other => (other, None),
        };
        windows.push(Window {
            id: key.clone(),
            label: label.to_owned(),
            used_percent: clamp_percent(used),
            window_minutes,
            resets_at: non_empty(bucket.get("resets_at")),
        });
    }
    windows
}

fn parse_codex_usage(data: &Map<String, Value>) -> Result<Vec<Window>, ProbeFailure> {
    let rate_limit = object(data.get("rate_limit"))?;
    let mut windows = Vec::new();
    for name in ["primary", "secondary"] {
        let Some(window) = rate_limit
            .get(&format!("{name}_window"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let Some(used) = finite_float(window.get("used_percent")) else {
            continue;
        };
        let window_minutes = whole_number(window.get("limit_window_seconds"))
            .filter(|seconds| *seconds > 0)
            .map(|seconds| seconds / 60);
        let label = match window_minutes {
            Some(300) => "5h",
            Some(1440) => "daily",
            Some(10080) => "weekly",
            _ => name,
        };
        windows.push(Window {
            id: name.to_owned(),
            label: label.to_owned(),
            used_percent: clamp_percent(used),
            window_minutes,
            resets_at: epoch_to_iso(window.get("reset_at")),
        });
    }
    Ok(windows)
}

fn antigravity_reset_time(value: Option<&Value>) -> Option<String> {
    non_empty(value).filter(|text| {
        parse_iso_micros(text).is_some_and(|moment| moment > EPOCH_RESET_SENTINEL_MICROS)
    })
}

/// Python `round(value, 4)`.
fn round4(value: f64) -> f64 {
    format!("{value:.4}").parse().unwrap_or(value)
}

fn parse_antigravity_usage(data: &Map<String, Value>) -> Result<Vec<Window>, ProbeFailure> {
    let command = object(data.get("command"))?;
    let groups = object(command.get("data"))?
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let mut windows = Vec::new();
    for group in groups {
        let name = non_empty(group.get("name"));
        let buckets = group.get("buckets").and_then(Value::as_array);
        for bucket in buckets.into_iter().flatten() {
            let Some(id) = non_empty(bucket.get("id")) else {
                continue;
            };
            let remaining = finite_float(bucket.get("remaining_fraction")).unwrap_or(0.0);
            let window = non_empty(bucket.get("window"));
            let label = match (&name, &window) {
                (Some(name), Some(window)) => format!("{name} {window}"),
                (Some(name), None) => name.clone(),
                (None, _) => id.clone(),
            };
            windows.push(Window {
                id,
                label,
                used_percent: clamp_percent(round4((1.0 - remaining) * 100.0)),
                window_minutes: window_to_minutes(window.as_deref()),
                resets_at: antigravity_reset_time(bucket.get("reset_time")),
            });
        }
    }
    Ok(windows)
}

fn has_not_logged_in(stdout: &str, stderr: &str) -> bool {
    [stdout, stderr]
        .iter()
        .any(|text| text.to_lowercase().contains(NOT_LOGGED_IN_MARKER))
}

fn cli_of(provider: &str) -> &str {
    if provider == "antigravity" {
        "agy"
    } else {
        provider
    }
}

impl Probes {
    fn enabled(&self) -> bool {
        enabled((self.env)("REFRACT_QUOTA_PROBE"))
    }

    fn login_file(&self, variable: &str, folder: &str, file: &str) -> Option<Map<String, Value>> {
        let chosen = (self.env)(variable).unwrap_or_default();
        let home = match chosen.trim() {
            "" => (self.home)().join(folder),
            chosen => expand_user(std::path::Path::new(chosen)),
        };
        let raw = std::fs::read(home.join(file)).ok()?;
        match parse_json(&String::from_utf8_lossy(&raw))? {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// The OAuth access token of Claude Code.
    fn claude_token(&self) -> Option<String> {
        let data = self.login_file("CLAUDE_CONFIG_DIR", ".claude", ".credentials.json")?;
        non_empty(data.get("claudeAiOauth")?.get("accessToken"))
    }

    /// The access token of Codex and its optional account ID.
    fn codex_login(&self) -> Option<(String, Option<String>)> {
        let data = self.login_file("CODEX_HOME", ".codex", "auth.json")?;
        let tokens = data.get("tokens")?;
        Some((
            non_empty(tokens.get("access_token"))?,
            non_empty(tokens.get("account_id")),
        ))
    }

    fn no_login(&self, provider: &str) -> ProbeFailure {
        let hint = if provider == "claude" && self.macos {
            "Run `claude` once; on macOS, the login can be in the Keychain".to_owned()
        } else {
            format!("Run `{}` once", cli_of(provider))
        };
        failure("no_login", hint)
    }

    fn fetch_json(
        &self,
        request: &ProbeRequest,
        provider: &str,
    ) -> Result<Map<String, Value>, ProbeFailure> {
        let body = (self.fetch)(request).map_err(|error| match error {
            FetchError::Status(401) => failure(
                "login_expired",
                format!("Run `{}` once to refresh the login", cli_of(provider)),
            ),
            FetchError::Status(300..=399) => failure("error", "redirect"),
            FetchError::Status(code) => failure("error", format!("HTTP {code}")),
            FetchError::Timeout => failure("error", "timeout"),
            FetchError::Network => failure("error", "network error"),
        })?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(failure("error", "response too large"));
        }
        match parse_json(&String::from_utf8_lossy(&body)) {
            Some(Value::Object(map)) => Ok(map),
            _ => Err(invalid_response()),
        }
    }

    fn claude(&self) -> Result<Vec<Window>, ProbeFailure> {
        let token = self.claude_token().ok_or_else(|| self.no_login("claude"))?;
        let data = self.fetch_json(&claude_request(&token), "claude")?;
        Ok(parse_claude_usage(&data))
    }

    fn codex(&self) -> Result<Vec<Window>, ProbeFailure> {
        let (token, account) = self.codex_login().ok_or_else(|| self.no_login("codex"))?;
        let data = self.fetch_json(&codex_request(&token, account.as_deref()), "codex")?;
        parse_codex_usage(&data)
    }

    fn antigravity(&self) -> Result<Vec<Window>, ProbeFailure> {
        let (code, stdout, stderr) = match (self.agy)() {
            Ok(Some(result)) => result,
            Ok(None) => return Err(self.no_login("antigravity")),
            Err(CommandError::TimedOut) => {
                return Err(failure("unavailable", "agy usage timed out"));
            }
            Err(CommandError::Io(_)) => return Err(failure("error", "failed to run agy")),
        };
        let rejected = |hint: &str| {
            if has_not_logged_in(&stdout, &stderr) {
                self.no_login("antigravity")
            } else {
                failure("error", hint)
            }
        };
        if code != 0 {
            return Err(rejected("agy usage failed"));
        }
        match parse_json(&stdout) {
            Some(Value::Object(data))
                if data.get("status").and_then(Value::as_str) == Some("SUCCESS") =>
            {
                parse_antigravity_usage(&data)
            }
            _ => Err(rejected("invalid response")),
        }
    }

    fn entry(&self, provider: &'static str) -> Entry {
        let windows = match provider {
            "claude" => self.claude(),
            "codex" => self.codex(),
            _ => self.antigravity(),
        };
        match windows {
            Ok(windows) => Entry {
                fetched_at: Some(utc_now_iso()),
                windows,
                ..Entry::new(provider, "ok", None)
            },
            Err(failure) => Entry::new(provider, failure.status, Some(failure.hint)),
        }
    }
}

fn claude_request(token: &str) -> ProbeRequest {
    ProbeRequest {
        url: CLAUDE_USAGE_URL,
        headers: vec![
            ("Accept", "application/json".to_owned()),
            ("Authorization", format!("Bearer {token}")),
            ("anthropic-beta", "oauth-2025-04-20".to_owned()),
            ("User-Agent", user_agent()),
        ],
    }
}

fn codex_request(token: &str, account: Option<&str>) -> ProbeRequest {
    let mut headers = vec![
        ("Accept", "*/*".to_owned()),
        ("Authorization", format!("Bearer {token}")),
        ("User-Agent", user_agent()),
    ];
    if let Some(account) = account {
        headers.push(("ChatGPT-Account-Id", account.to_owned()));
    }
    ProbeRequest {
        url: CODEX_USAGE_URL,
        headers,
    }
}

#[derive(Default)]
struct Slot {
    entry: Option<Entry>,
    cached_at: f64,
    last_good: Option<(Vec<Window>, Option<String>)>,
}

/// The cached quota monitor. One probe runs at a time for each provider.
pub struct QuotaMonitor {
    clock: Clock,
    ttl_s: Mutex<f64>,
    probes: Probes,
    slots: HashMap<&'static str, Mutex<Slot>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl QuotaMonitor {
    pub fn new(ttl_s: f64) -> Self {
        Self::with_probes(ttl_s, monotonic_clock(), Probes::default())
    }

    fn with_probes(ttl_s: f64, clock: Clock, probes: Probes) -> Self {
        Self {
            clock,
            ttl_s: Mutex::new(ttl_s),
            probes,
            slots: PROVIDERS
                .into_iter()
                .map(|provider| (provider, Mutex::default()))
                .collect(),
        }
    }

    /// Set the seconds that a reading stays fresh. A config reload calls this.
    pub fn set_ttl_s(&self, ttl_s: f64) {
        *locked(&self.ttl_s) = ttl_s;
    }

    /// The normalized entry of `provider`, with at most one probe in each cache window. It blocks during a probe.
    pub fn read_entry(&self, provider: &str, force: bool) -> Result<Value, String> {
        let Some((provider, slot)) = self.slots.get_key_value(provider) else {
            return Err(format!(
                "Unknown quota provider: {}",
                refract_agent_cli::args::py_repr(provider)
            ));
        };
        if !self.probes.enabled() {
            return Ok(Entry::new(provider, "disabled", Some(DISABLED_HINT.to_owned())).to_value());
        }
        let mut slot = locked(slot);
        let ttl_s = *locked(&self.ttl_s);
        let window = if force {
            ttl_s.min(REFRESH_MIN_INTERVAL_S)
        } else {
            ttl_s
        };
        if let Some(entry) = &slot.entry
            && (self.clock)() - slot.cached_at < window
        {
            return Ok(entry.to_value());
        }
        let mut entry = self.probes.entry(provider);
        if entry.status == "ok" {
            if !entry.windows.is_empty() {
                slot.last_good = Some((entry.windows.clone(), entry.fetched_at.clone()));
            }
        } else {
            if let Some((windows, fetched_at)) = &slot.last_good {
                entry.stale = true;
                entry.windows = windows.clone();
                entry.fetched_at = fetched_at.clone();
            }
            if entry.status != "no_login" {
                tracing::warn!(
                    event = "quotas.probe_failed",
                    provider = *provider,
                    status = entry.status,
                    "Quota probe failed for {provider} ({})",
                    entry.status
                );
            }
        }
        let value = entry.to_value();
        slot.entry = Some(entry);
        slot.cached_at = (self.clock)();
        Ok(value)
    }
}

impl QuotaSource for QuotaMonitor {
    fn probing_enabled(&self) -> bool {
        self.probes.enabled()
    }

    fn read(&self, provider: &str, force: bool) -> Value {
        self.read_entry(provider, force).unwrap_or(Value::Null)
    }

    fn ttl_s(&self) -> f64 {
        *locked(&self.ttl_s)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::runner::test_support::{capture_logs, events_named};

    const CLAUDE: &str = include_str!("../../../../server/tests/fixtures/quotas/claude_usage.json");
    const CODEX: &str = include_str!("../../../../server/tests/fixtures/quotas/codex_usage.json");
    const AGY: &str =
        include_str!("../../../../server/tests/fixtures/quotas/antigravity_usage.json");

    /// A machine with its own home directory, environment, network, and clock.
    struct Machine {
        home: tempfile::TempDir,
        env: Arc<Mutex<HashMap<String, String>>>,
        now: Arc<Mutex<f64>>,
        calls: Arc<AtomicUsize>,
        probes: Probes,
    }

    impl Machine {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let env: Arc<Mutex<HashMap<String, String>>> = Arc::default();
            let (read, root) = (env.clone(), home.path().to_owned());
            let probes = Probes {
                env: Arc::new(move |name| read.lock().unwrap().get(name).cloned()),
                home: Arc::new(move || root.clone()),
                fetch: Arc::new(|_| panic!("no test reaches the network")),
                agy: Arc::new(|| panic!("no test runs agy")),
                macos: false,
            };
            Self {
                home,
                env,
                now: Arc::new(Mutex::new(0.0)),
                calls: Arc::default(),
                probes,
            }
        }

        fn set_env(&self, name: &str, value: &str) {
            self.env
                .lock()
                .unwrap()
                .insert(name.to_owned(), value.to_owned());
        }

        fn write(&self, path: &str, value: &Value) -> PathBuf {
            let path = self.home.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, value.to_string()).unwrap();
            path
        }

        fn claude_login(&self) -> PathBuf {
            self.write(
                ".claude/.credentials.json",
                &json!({"claudeAiOauth": {"accessToken": "claude-secret"}}),
            )
        }

        fn codex_login(&self) -> PathBuf {
            self.write(
                ".codex/auth.json",
                &json!({"tokens": {"access_token": "codex-secret", "account_id": "acct-secret"}}),
            )
        }

        fn on_fetch(
            &mut self,
            reply: impl Fn(&ProbeRequest) -> Result<Vec<u8>, FetchError> + Send + Sync + 'static,
        ) {
            let calls = self.calls.clone();
            self.probes.fetch = Arc::new(move |request| {
                calls.fetch_add(1, Ordering::SeqCst);
                reply(request)
            });
        }

        fn on_agy(&mut self, reply: impl Fn() -> AgyResult + Send + Sync + 'static) {
            self.probes.agy = Arc::new(reply);
        }

        fn agy_text(&mut self, code: i32, stdout: &str, stderr: &str) {
            let (stdout, stderr) = (stdout.to_owned(), stderr.to_owned());
            self.on_agy(move || Ok(Some((code, stdout.clone(), stderr.clone()))));
        }

        fn probe(&self, provider: &'static str) -> Value {
            self.probes.entry(provider).to_value()
        }

        fn monitor(&self) -> QuotaMonitor {
            let now = self.now.clone();
            QuotaMonitor::with_probes(
                CACHE_TTL_S,
                Arc::new(move || *now.lock().unwrap()),
                self.probes.clone(),
            )
        }

        fn at(&self, now: f64) {
            *self.now.lock().unwrap() = now;
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    fn window(id: &str, label: &str, used: f64, minutes: Value, resets_at: Value) -> Value {
        json!({"id": id, "label": label, "used_percent": used, "window_minutes": minutes, "resets_at": resets_at})
    }

    fn header<'a>(request: &'a ProbeRequest, name: &str) -> Option<&'a str> {
        let found = request.headers.iter().find(|(key, _)| *key == name);
        found.map(|(_, value)| value.as_str())
    }

    #[test]
    fn a_window_label_gives_its_minutes() {
        for (raw, expected) in [
            (Some("weekly"), Some(10080)),
            (Some("WEEKLY"), Some(10080)),
            (Some("daily"), Some(1440)),
            (Some("monthly"), Some(43200)),
            (Some("5h"), Some(300)),
            (Some("30m"), Some(30)),
            (None, None),
            (Some(""), None),
            (Some("unrecognized"), None),
        ] {
            assert_eq!(window_to_minutes(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn logins_come_from_the_default_home_or_the_override() {
        let machine = Machine::new();
        assert_eq!(machine.probes.claude_token(), None);
        assert_eq!(machine.probes.codex_login(), None);
        machine.write(
            ".claude/quota_tracker_creds.json",
            &json!({"session_key": "cookie"}),
        );
        assert_eq!(machine.probes.claude_token(), None);
        machine.claude_login();
        machine.codex_login();
        assert_eq!(
            machine.probes.claude_token().as_deref(),
            Some("claude-secret")
        );
        assert_eq!(
            machine.probes.codex_login(),
            Some(("codex-secret".to_owned(), Some("acct-secret".to_owned())))
        );
        machine.write(
            "other/.credentials.json",
            &json!({"claudeAiOauth": {"accessToken": "tok-override"}}),
        );
        machine.write(
            "other/auth.json",
            &json!({"tokens": {"access_token": "tok-2"}}),
        );
        let other = machine.home.path().join("other");
        machine.set_env("CLAUDE_CONFIG_DIR", &other.to_string_lossy());
        machine.set_env("CODEX_HOME", &other.to_string_lossy());
        assert_eq!(
            machine.probes.claude_token().as_deref(),
            Some("tok-override")
        );
        assert_eq!(
            machine.probes.codex_login(),
            Some(("tok-2".to_owned(), None))
        );
        std::fs::write(other.join(".credentials.json"), "{not json").unwrap();
        assert_eq!(machine.probes.claude_token(), None);
    }

    #[test]
    fn requests_carry_the_expected_url_and_headers() {
        let claude = claude_request("tok-claude");
        assert_eq!(claude.url, "https://api.anthropic.com/api/oauth/usage");
        assert_eq!(header(&claude, "Authorization"), Some("Bearer tok-claude"));
        assert_eq!(header(&claude, "anthropic-beta"), Some("oauth-2025-04-20"));
        let agent = format!("refract/{}", crate::VERSION);
        assert_eq!(header(&claude, "User-Agent"), Some(agent.as_str()));
        let codex = codex_request("tok-codex", Some("acct-42"));
        assert_eq!(codex.url, "https://chatgpt.com/backend-api/wham/usage");
        assert_eq!(header(&codex, "Authorization"), Some("Bearer tok-codex"));
        assert_eq!(header(&codex, "ChatGPT-Account-Id"), Some("acct-42"));
        assert_eq!(header(&codex, "User-Agent"), Some(agent.as_str()));
        assert_eq!(
            header(&codex_request("tok", None), "ChatGPT-Account-Id"),
            None
        );
    }

    #[test]
    fn the_claude_fixture_parses_and_keeps_unknown_buckets() {
        let mut machine = Machine::new();
        machine.claude_login();
        machine.on_fetch(|_| Ok(CLAUDE.as_bytes().to_vec()));
        let entry = machine.probe("claude");
        assert_eq!(
            entry.as_object().unwrap().keys().collect::<Vec<_>>(),
            [
                "id",
                "label",
                "status",
                "stale",
                "fetched_at",
                "hint",
                "windows"
            ]
        );
        assert_eq!(
            (
                &entry["id"],
                &entry["label"],
                &entry["status"],
                &entry["stale"],
                &entry["hint"]
            ),
            (
                &json!("claude"),
                &json!("Claude"),
                &json!("ok"),
                &json!(false),
                &Value::Null
            )
        );
        assert!(entry["fetched_at"].as_str().unwrap().ends_with("+00:00"));
        assert_eq!(
            entry["windows"],
            json!([
                window(
                    "five_hour",
                    "5h",
                    22.0,
                    json!(300),
                    json!("2026-05-09T19:10:00.814908+00:00")
                ),
                window(
                    "seven_day",
                    "weekly",
                    43.0,
                    json!(10080),
                    json!("2026-05-13T05:00:00.814930+00:00")
                ),
                window(
                    "seven_day_omelette",
                    "seven_day_omelette",
                    85.0,
                    Value::Null,
                    json!("2026-05-13T05:00:00.814944+00:00")
                ),
            ])
        );
        assert_eq!(machine.calls(), 1);
    }

    #[test]
    fn the_codex_fixture_parses_with_epoch_resets() {
        let mut machine = Machine::new();
        machine.codex_login();
        machine.on_fetch(|_| Ok(CODEX.as_bytes().to_vec()));
        let entry = machine.probe("codex");
        assert_eq!(
            (&entry["label"], &entry["status"]),
            (&json!("Codex"), &json!("ok"))
        );
        assert_eq!(
            entry["windows"],
            json!([{"id": "primary", "label": "5h", "used_percent": 1.0, "window_minutes": 300, "resets_at": "2026-05-09T16:16:42+00:00"}, {"id": "secondary", "label": "weekly", "used_percent": 71.0, "window_minutes": 10080, "resets_at": "2026-05-12T18:33:04+00:00"}])
        );
    }

    #[test]
    fn the_antigravity_fixture_parses() {
        let mut machine = Machine::new();
        machine.agy_text(0, AGY, "");
        let entry = machine.probe("antigravity");
        assert_eq!(
            (&entry["label"], &entry["status"]),
            (&json!("Antigravity"), &json!("ok"))
        );
        assert_eq!(
            entry["windows"],
            json!([{"id": "gemini-weekly", "label": "Gemini Models weekly", "used_percent": 28.9966, "window_minutes": 10080, "resets_at": "2026-12-13T01:43:15Z"}, {"id": "gemini-5h", "label": "Gemini Models 5h", "used_percent": 6.4634, "window_minutes": 300, "resets_at": "2026-12-08T19:37:58Z"}, {"id": "3p-weekly", "label": "Claude and GPT models weekly", "used_percent": 0.0, "window_minutes": 10080, "resets_at": null}, {"id": "3p-5h", "label": "Claude and GPT models 5h", "used_percent": 0.0, "window_minutes": 300, "resets_at": null}])
        );
    }

    #[test]
    fn antigravity_edge_values_keep_the_python_result() {
        let mut machine = Machine::new();
        let payload = json!({"status": "SUCCESS", "command": {"data": {"groups": [
            "not a group",
            {"name": "No buckets", "buckets": {}},
            {"buckets": [
                {"id": "gemini-pro", "window": "daily", "reset_time": "1970-01-01T00:00:01Z"},
                {"id": "   ", "window": "5h", "remaining_fraction": 0.5},
                {"window": "weekly", "remaining_fraction": 0.5},
            ]},
            {"name": "Edge Models", "buckets": [
                {"id": "edge-nan", "window": "30m", "remaining_fraction": "NaN", "reset_time": "not-a-timestamp"},
                {"id": "edge-over", "window": "5h", "remaining_fraction": 1.5, "reset_time": "1969-12-31T23:59:59Z"},
                {"id": "edge-under", "remaining_fraction": -0.25, "reset_time": "1970-01-01T00:00:02Z"},
            ]},
            {"name": "Not logged in models", "buckets": [
                {"id": "b", "window": "5h", "remaining_fraction": 0.6, "reset_time": "2026-12-09T12:00:00Z"}
            ]},
        ]}}});
        machine.agy_text(0, &payload.to_string(), "");
        assert_eq!(
            machine.probe("antigravity")["windows"],
            json!([
                window("gemini-pro", "gemini-pro", 100.0, json!(1440), Value::Null),
                window("edge-nan", "Edge Models 30m", 100.0, json!(30), Value::Null),
                window("edge-over", "Edge Models 5h", 0.0, json!(300), Value::Null),
                window(
                    "edge-under",
                    "Edge Models",
                    100.0,
                    Value::Null,
                    json!("1970-01-01T00:00:02Z")
                ),
                window(
                    "b",
                    "Not logged in models 5h",
                    40.0,
                    json!(300),
                    json!("2026-12-09T12:00:00Z")
                ),
            ])
        );
    }

    #[test]
    fn a_disabled_monitor_reads_no_file_and_returns_no_cached_window() {
        let mut machine = Machine::new();
        machine.claude_login();
        machine.on_fetch(|_| Ok(CLAUDE.as_bytes().to_vec()));
        let monitor = machine.monitor();
        assert!(QuotaSource::probing_enabled(&monitor));
        assert_eq!(monitor.read("claude", false)["status"], "ok");
        machine.set_env("REFRACT_QUOTA_PROBE", " 0 ");
        assert!(!QuotaSource::probing_enabled(&monitor));
        for provider in PROVIDERS {
            let entry = monitor.read(provider, true);
            assert_eq!(entry["id"], provider);
            assert_eq!(
                (&entry["status"], &entry["hint"]),
                (&json!("disabled"), &json!("Quota probes are off"))
            );
            assert_eq!(
                (&entry["stale"], &entry["fetched_at"], &entry["windows"]),
                (&json!(false), &Value::Null, &json!([]))
            );
        }
        assert_eq!(machine.calls(), 1);
    }

    #[test]
    fn a_missing_login_names_the_command() {
        let mut machine = Machine::new();
        machine.on_agy(|| Ok(None));
        for (provider, cli) in [
            ("claude", "claude"),
            ("codex", "codex"),
            ("antigravity", "agy"),
        ] {
            let entry = machine.probe(provider);
            assert_eq!(entry["status"], "no_login");
            assert_eq!(entry["hint"], format!("Run `{cli}` once"));
        }
        machine.probes.macos = true;
        assert!(
            machine.probe("claude")["hint"]
                .as_str()
                .unwrap()
                .contains("Keychain")
        );
    }

    #[test]
    fn agy_output_maps_to_a_fixed_status_and_hint() {
        let mut machine = Machine::new();
        let success = r#"{"status": "SUCCESS""#;
        for (code, stdout, stderr, status, hint) in [
            (
                1,
                "",
                "You are not logged into Antigravity.\n",
                "no_login",
                "Run `agy` once",
            ),
            (
                0,
                "You are not logged into Antigravity.\n",
                "",
                "no_login",
                "Run `agy` once",
            ),
            (
                2,
                "ERROR: User NOT LOGGED IN",
                "",
                "no_login",
                "Run `agy` once",
            ),
            (
                0,
                r#"{"status": "ERROR", "response": "Not logged in"}"#,
                "",
                "no_login",
                "Run `agy` once",
            ),
            (1, "raw-leak", "raw-leak", "error", "agy usage failed"),
            (0, "{not json raw-leak", "", "error", "invalid response"),
            (0, "[]", "", "error", "invalid response"),
            (0, "null", "", "error", "invalid response"),
            (
                0,
                r#"{"status": "ERROR", "response": "raw-leak"}"#,
                "",
                "error",
                "invalid response",
            ),
            (
                0,
                r#"{"command": {"data": {"groups": []}}}"#,
                "",
                "error",
                "invalid response",
            ),
            (0, &format!("{success}}}"), "", "error", "invalid response"),
            (
                0,
                &format!("{success}, \"command\": {{}}}}"),
                "",
                "error",
                "invalid response",
            ),
            (
                0,
                &format!("{success}, \"command\": {{\"data\": {{}}}}}}"),
                "",
                "error",
                "invalid response",
            ),
            (
                0,
                &format!("{success}, \"command\": {{\"data\": {{\"groups\": {{}}}}}}}}"),
                "",
                "error",
                "invalid response",
            ),
        ] {
            machine.agy_text(code, stdout, stderr);
            let entry = machine.probe("antigravity");
            assert_eq!(
                (&entry["status"], &entry["hint"]),
                (&json!(status), &json!(hint)),
                "{stdout}"
            );
            assert_eq!(entry["windows"], json!([]));
            assert!(!entry.to_string().contains("raw-leak"));
        }
        machine.on_agy(|| Err(CommandError::TimedOut));
        let entry = machine.probe("antigravity");
        assert_eq!(
            (&entry["status"], &entry["hint"]),
            (&json!("unavailable"), &json!("agy usage timed out"))
        );
        machine.on_agy(|| {
            Err(CommandError::Io(std::io::Error::other(
                "cannot execute /secret/bin/agy",
            )))
        });
        let entry = machine.probe("antigravity");
        assert_eq!(
            (&entry["status"], &entry["hint"]),
            (&json!("error"), &json!("failed to run agy"))
        );
    }

    #[test]
    fn a_failed_request_maps_to_a_fixed_status_and_hint() {
        for (error, status, hint) in [
            (
                FetchError::Status(401),
                "login_expired",
                "Run `claude` once to refresh the login",
            ),
            (FetchError::Status(302), "error", "redirect"),
            (FetchError::Status(429), "error", "HTTP 429"),
            (FetchError::Status(503), "error", "HTTP 503"),
            (FetchError::Timeout, "error", "timeout"),
            (FetchError::Network, "error", "network error"),
        ] {
            let mut machine = Machine::new();
            machine.claude_login();
            machine.on_fetch(move |_| Err(error));
            let entry = machine.probe("claude");
            assert_eq!(
                (&entry["status"], &entry["hint"]),
                (&json!(status), &json!(hint))
            );
            assert_eq!(entry["windows"], json!([]));
        }
    }

    #[test]
    fn an_unusable_body_maps_to_an_error() {
        let mut machine = Machine::new();
        machine.codex_login();
        let large = format!("{{{}}}", " ".repeat(MAX_RESPONSE_BYTES + 10));
        for (body, hint) in [
            ("{not json", "invalid response"),
            ("[]", "invalid response"),
            ("null", "invalid response"),
            (r#"{"other": "no rate_limit"}"#, "invalid response"),
            (large.as_str(), "response too large"),
        ] {
            let body = body.to_owned();
            machine.on_fetch(move |_| Ok(body.clone().into_bytes()));
            let entry = machine.probe("codex");
            assert_eq!(
                (&entry["status"], &entry["hint"]),
                (&json!("error"), &json!(hint))
            );
        }
    }

    #[test]
    fn an_infinite_codex_window_has_no_minutes() {
        let mut machine = Machine::new();
        machine.codex_login();
        machine.on_fetch(|_| {
            Ok(
                br#"{"note": "a \" NaN", "rate_limit": {"primary_window": {"used_percent": 25,
                "limit_window_seconds": Infinity, "reset_at": 1778343402}}}"#
                    .to_vec(),
            )
        });
        assert_eq!(
            machine.probe("codex")["windows"],
            json!([window(
                "primary",
                "primary",
                25.0,
                Value::Null,
                json!("2026-05-09T16:16:42+00:00")
            )])
        );
    }

    /// Start a server that answers each request with `reply` and counts them.
    fn server(reply: String) -> (String, Arc<AtomicUsize>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/usage", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, calls)
    }

    #[test]
    fn a_real_request_reads_a_capped_body_and_follows_no_redirect() {
        let get = |url: String| {
            let request = ProbeRequest {
                url: url.leak(),
                headers: claude_request("tok").headers,
            };
            fetch(&request)
        };
        let (target, target_calls) =
            server("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".into());
        assert_eq!(get(target.clone()), Ok(b"{}".to_vec()));
        for code in [301, 302, 303, 307, 308] {
            let (url, calls) = server(format!(
                "HTTP/1.1 {code} X\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ));
            assert_eq!(get(url), Err(FetchError::Status(code)));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
        assert_eq!(target_calls.load(Ordering::SeqCst), 1);
        let size = MAX_RESPONSE_BYTES * 2;
        let (url, _) = server(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n{}",
            " ".repeat(size)
        ));
        assert_eq!(get(url).unwrap().len(), MAX_RESPONSE_BYTES + 1);
        assert_eq!(
            get("http://127.0.0.1:1/usage".into()),
            Err(FetchError::Network)
        );
    }

    #[test]
    fn a_reading_stays_cached_until_the_ttl_or_a_forced_read() {
        let mut machine = Machine::new();
        machine.claude_login();
        let calls = machine.calls.clone();
        machine.on_fetch(move |_| {
            let used = calls.load(Ordering::SeqCst) * 10;
            Ok(json!({"five_hour": {"utilization": used}})
                .to_string()
                .into_bytes())
        });
        let monitor = machine.monitor();
        let used = |force| monitor.read("claude", force)["windows"][0]["used_percent"].clone();
        for (now, force, expected, calls) in [
            (100.0, false, 10.0, 1),
            (109.9, true, 10.0, 1),
            (110.0, true, 20.0, 2),
            (115.0, true, 20.0, 2),
            (125.0, false, 20.0, 2),
            (125.0, true, 30.0, 3),
            (424.9, false, 30.0, 3),
            (425.0, false, 40.0, 4),
        ] {
            machine.at(now);
            assert_eq!(used(force), json!(expected), "{now}");
            assert_eq!(machine.calls(), calls, "{now}");
        }
        monitor.set_ttl_s(5.0);
        assert_eq!(monitor.ttl_s(), 5.0);
        machine.at(430.0);
        assert_eq!(used(false), json!(50.0));
        assert!(monitor.read_entry("unknown", false).is_err());
    }

    #[test]
    fn a_failure_keeps_the_last_good_windows_as_stale() {
        let mut machine = Machine::new();
        let login = machine.claude_login();
        let mode = Arc::new(Mutex::new(Ok(CLAUDE.as_bytes().to_vec())));
        let reply = mode.clone();
        machine.on_fetch(move |_| reply.lock().unwrap().clone());
        let monitor = machine.monitor();
        let good = monitor.read("claude", false);
        assert_eq!(
            (&good["status"], &good["stale"]),
            (&json!("ok"), &json!(false))
        );
        let stale = |now: f64, status: &str| {
            machine.at(now);
            let entry = monitor.read("claude", false);
            assert_eq!(
                (&entry["status"], &entry["stale"]),
                (&json!(status), &json!(true))
            );
            assert_eq!(entry["windows"], good["windows"]);
            assert_eq!(entry["fetched_at"], good["fetched_at"]);
        };
        *mode.lock().unwrap() = Err(FetchError::Status(503));
        stale(301.0, "error");
        *mode.lock().unwrap() = Err(FetchError::Status(401));
        stale(602.0, "login_expired");
        std::fs::remove_file(login).unwrap();
        stale(903.0, "no_login");
        machine.claude_login();
        *mode.lock().unwrap() = Ok(br#"{"five_hour": {"utilization": 99.0}}"#.to_vec());
        machine.at(1204.0);
        let recovered = monitor.read("claude", false);
        assert_eq!(
            (&recovered["status"], &recovered["stale"]),
            (&json!("ok"), &json!(false))
        );
        assert_eq!(recovered["windows"][0]["used_percent"], 99.0);
    }

    #[test]
    fn a_failure_is_cached_and_logged_once_without_a_secret() {
        let mut machine = Machine::new();
        machine.claude_login();
        machine.codex_login();
        machine.on_fetch(|_| Err(FetchError::Timeout));
        let monitor = machine.monitor();
        let (_guard, events) = capture_logs();
        let first = monitor.read("claude", false);
        machine.at(30.0);
        assert_eq!(monitor.read("claude", false), first);
        machine.at(300.0);
        monitor.read("claude", false);
        monitor.read("codex", false);
        let logged = events_named(&events, "quotas.probe_failed");
        assert_eq!(logged.len(), 3);
        assert_eq!(machine.calls(), 3);
        assert_eq!(logged[0].level, tracing::Level::WARN);
        assert_eq!(
            logged[0].field("message"),
            "Quota probe failed for claude (error)"
        );
        let dump = format!("{:?}{first}", events.lock().unwrap());
        for secret in [
            "claude-secret",
            "codex-secret",
            "acct-secret",
            "credentials",
        ] {
            assert!(!dump.contains(secret), "{secret}");
        }
    }

    #[test]
    fn two_readers_share_one_probe_and_providers_do_not_block_each_other() {
        let mut machine = Machine::new();
        machine.claude_login();
        machine.codex_login();
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
        machine.on_fetch(move |request| {
            if request.url.contains("anthropic.com") {
                entered_tx.lock().unwrap().send(()).unwrap();
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                return Ok(CLAUDE.as_bytes().to_vec());
            }
            Ok(CODEX.as_bytes().to_vec())
        });
        let monitor = Arc::new(machine.monitor());
        let read = || {
            let monitor = monitor.clone();
            std::thread::spawn(move || monitor.read("claude", false))
        };
        let first = read();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = read();
        assert_eq!(monitor.read("codex", false)["status"], "ok");
        std::thread::sleep(Duration::from_millis(50));
        release.send(()).unwrap();
        let (first, second) = (first.join().unwrap(), second.join().unwrap());
        assert_eq!(first["status"], "ok");
        assert_eq!(first, second);
        assert_eq!(machine.calls(), 2);
    }

    #[test]
    fn the_agy_probe_runs_usage_json_with_the_usage_timeout() {
        let (args, timeout) = agy_usage(|args, timeout| (args.join(" "), timeout));
        assert_eq!(args, "usage --json");
        assert_eq!(timeout, Duration::from_secs(20));
    }
}
