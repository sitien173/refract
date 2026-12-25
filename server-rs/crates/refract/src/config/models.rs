//! Port of `server/src/refract/config/models.py`: the runtime config values and the file schema.
//!
//! The Python file schema is a strict pydantic model. This module checks a parsed TOML table by hand and
//! reports the same error code and location in the same order, so the safe messages match.

use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use toml::{Table, Value};

use crate::config::inspection::{ConfigIssue, Loc, LocSeg, RawError, loc, loc_slice};
use crate::config::reasoning::is_reasoning_value;
use crate::logging_setup::is_log_file_disabled;

pub const DEFAULT_PORT: u16 = 8765;
pub const DEFAULT_ASK_TIMEOUT_S: u64 = 300;
pub const DEFAULT_SESSION_ASK_TIMEOUT_S: u64 = 600;
pub const DEFAULT_HOST_JOB_LEASE_S: u64 = 3600;
pub const DEFAULT_QUOTA_THRESHOLD_PERCENT: u8 = 95;
pub const DEFAULT_QUOTA_POLL_INTERVAL_S: u64 = 300;
pub const REFRACT_DIR: &str = ".refract";
pub const CONFIG_FILE: &str = "config.toml";
pub const SCHEMA_VERSION: i64 = 4;
pub const DEFAULT_STRATEGY: &str = "quota-first";
pub const DEFAULT_CHECKPOINT_MAX_BYTES: u64 = 1_073_741_824;
pub const DEFAULT_CHECKPOINT_MAX_FILE_BYTES: u64 = 52_428_800;

/// The retry codes that a target can list.
pub const RETRY_CODES: [&str; 14] = [
    "timeout",
    "service_error",
    "execution_error",
    "stdin_failed",
    "no_output",
    "context_overflow",
    "bad_cwd",
    "invalid_prompt",
    "invalid_args",
    "unsupported_option",
    "invalid_model",
    "missing_cli",
    "spawn_failed",
    "auth",
];
/// The backends that a target can use.
pub const BACKEND_NAMES: [&str; 4] = ["agy", "codex", "pi", "claude"];
/// The log levels that the config file accepts.
pub const LOG_LEVELS: [&str; 5] = ["CRITICAL", "ERROR", "WARNING", "INFO", "DEBUG"];
/// The route strategies.
pub const ROUTE_STRATEGIES: [&str; 5] = [
    "quota-first",
    "round-robin",
    "quota-balanced",
    "weighted",
    "least-active",
];

// Runtime values built from a validated file. Other modules import these names.

/// The retry policy of a target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetryPolicy {
    pub attempts: u64,
    pub codes: Vec<String>,
    pub patterns: Vec<String>,
}

/// One target. The debug text leaves out `env`, because its values can be credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct TargetConfig {
    pub id: String,
    pub backend: String,
    pub model: String,
    pub backend_profile: String,
    pub reasoning: String,
    pub system_prompt: String,
    pub args: Vec<String>,
    pub max_concurrency: u64,
    pub retry: RetryPolicy,
    pub env: IndexMap<String, String>,
}

impl TargetConfig {
    /// A target with the default settings.
    pub fn new(id: impl Into<String>, backend: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            backend: backend.into(),
            model: String::new(),
            backend_profile: String::new(),
            reasoning: String::new(),
            system_prompt: String::new(),
            args: Vec::new(),
            max_concurrency: 1,
            retry: RetryPolicy::default(),
            env: IndexMap::new(),
        }
    }
}

impl fmt::Debug for TargetConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetConfig")
            .field("id", &self.id)
            .field("backend", &self.backend)
            .field("model", &self.model)
            .field("backend_profile", &self.backend_profile)
            .field("reasoning", &self.reasoning)
            .field("system_prompt", &self.system_prompt)
            .field("args", &self.args)
            .field("max_concurrency", &self.max_concurrency)
            .field("retry", &self.retry)
            .finish_non_exhaustive()
    }
}

/// Targets, timeout, reasoning override, and route strategy for one agent inside a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetSelection {
    pub targets: Vec<String>,
    pub timeout_s: u64,
    pub reasoning: String,
    pub strategy: String,
    pub weights: Vec<(String, u64)>,
}

impl TargetSelection {
    /// A selection with the default timeout, reasoning, strategy, and weights.
    pub fn new(targets: Vec<String>) -> Self {
        Self::with_timeout(targets, 0)
    }

    /// A selection with a timeout.
    pub fn with_timeout(targets: Vec<String>, timeout_s: u64) -> Self {
        Self {
            targets,
            timeout_s,
            reasoning: String::new(),
            strategy: DEFAULT_STRATEGY.to_owned(),
            weights: Vec::new(),
        }
    }
}

/// The normalized raw declaration of one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileDeclaration {
    pub extends: Option<String>,
    pub agents: IndexMap<String, TargetSelection>,
}

/// Application log sinks and the retention policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggingConfig {
    pub level: String,
    pub file: Option<PathBuf>,
    pub max_bytes: u64,
    pub backup_count: u64,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "INFO".to_owned(),
            file: None,
            max_bytes: 10 * 1024 * 1024,
            backup_count: 5,
        }
    }
}

/// Desktop notification settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationsConfig {
    pub enabled: bool,
}

/// Checkpoint capture limits, extra exclude globs, and globs whose diff text a review patch leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointConfig {
    pub max_bytes: u64,
    pub max_file_bytes: u64,
    pub exclude: Vec<String>,
    pub patch_exclude: Vec<String>,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_CHECKPOINT_MAX_BYTES,
            max_file_bytes: DEFAULT_CHECKPOINT_MAX_FILE_BYTES,
            exclude: Vec::new(),
            patch_exclude: Vec::new(),
        }
    }
}

/// The key of a profile issue: `(profile, Some(agent))` for an entry issue and `(profile, None)` for a
/// profile issue.
pub type ProfileIssueKey = (String, Option<String>);
/// The issues of the profiles, in the order that the loader found them.
pub type ProfileIssues = IndexMap<ProfileIssueKey, ConfigIssue>;
/// The resolved agent map of each profile.
pub type ProfileMaps = IndexMap<String, IndexMap<String, TargetSelection>>;

/// The daemon configuration: the python `DaemonConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub home: PathBuf,
    pub host: String,
    pub port: u16,
    pub max_jobs: u64,
    pub default_profile: String,
    pub targets: Vec<TargetConfig>,
    pub profiles: ProfileMaps,
    pub profile_declarations: IndexMap<String, ProfileDeclaration>,
    pub profile_issues: ProfileIssues,
    pub config_path: Option<PathBuf>,
    pub config_revision: String,
    pub config_modification_time: String,
    pub config_loaded_at: String,
    pub logging: LoggingConfig,
    pub notifications: NotificationsConfig,
    pub checkpoint: CheckpointConfig,
    pub breaker_failure_threshold: u64,
    pub breaker_base_cooldown_s: u64,
    pub breaker_max_cooldown_s: u64,
    pub ask_timeout_s: u64,
    pub mcp_auth: bool,
    pub remote_access: bool,
    pub quota_threshold_percent: u8,
    pub quota_poll_interval_s: u64,
    pub default_strategy: String,
    pub session_ask_timeout_s: u64,
    pub host_job_lease_s: u64,
    pub telegram_user_id: Option<u64>,
}

impl Config {
    /// A configuration with every default and no targets or profiles.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            host: "127.0.0.1".to_owned(),
            port: DEFAULT_PORT,
            max_jobs: 4,
            default_profile: String::new(),
            targets: Vec::new(),
            profiles: IndexMap::new(),
            profile_declarations: IndexMap::new(),
            profile_issues: IndexMap::new(),
            config_path: None,
            config_revision: String::new(),
            config_modification_time: String::new(),
            config_loaded_at: String::new(),
            logging: LoggingConfig::default(),
            notifications: NotificationsConfig::default(),
            checkpoint: CheckpointConfig::default(),
            breaker_failure_threshold: 3,
            breaker_base_cooldown_s: 60,
            breaker_max_cooldown_s: 900,
            ask_timeout_s: DEFAULT_ASK_TIMEOUT_S,
            mcp_auth: false,
            remote_access: false,
            quota_threshold_percent: DEFAULT_QUOTA_THRESHOLD_PERCENT,
            quota_poll_interval_s: DEFAULT_QUOTA_POLL_INTERVAL_S,
            default_strategy: DEFAULT_STRATEGY.to_owned(),
            session_ask_timeout_s: DEFAULT_SESSION_ASK_TIMEOUT_S,
            host_job_lease_s: DEFAULT_HOST_JOB_LEASE_S,
            telegram_user_id: None,
        }
    }

    /// The path of the SQLite database.
    pub fn database_path(&self) -> PathBuf {
        self.home.join("refract.db")
    }

    /// The global source revision that this catalog uses.
    pub fn revision(&self) -> &str {
        &self.config_revision
    }
}

/// Return the error code for argv that overrides transport or workspace limits.
pub fn args_violation(backend: &str, args: &[String]) -> Option<&'static str> {
    if args.iter().any(|item| item.contains('\0')) {
        return Some("args_nul");
    }
    if args.iter().any(|item| item == "--") {
        return Some("args_reserved_token");
    }
    if backend == "codex"
        && args.iter().any(|item| {
            item == "--cd"
                || item == "-C"
                || item.starts_with("--cd=")
                || (item.starts_with("-C") && item.len() > 2)
        })
    {
        return Some("args_workspace_override");
    }
    None
}

/// True when `name` matches the agent name pattern `[a-z0-9][a-z0-9-]{0,63}`.
pub fn is_valid_agent_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Strip whitespace like Python `str.strip()`, which also treats the separators U+001C to U+001F as space.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(is_py_space)
}

// File schema. Every model forbids unknown keys and uses strict types.

type Errors = Vec<RawError>;

fn push(errs: &mut Errors, code: &'static str, at: &[LocSeg]) {
    errs.push(RawError {
        code,
        loc: at.to_vec(),
    });
}

fn child(base: &[LocSeg], seg: impl Into<LocSeg>) -> Loc {
    let mut at = base.to_vec();
    at.push(seg.into());
    at
}

fn strict_str(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        _ => {
            push(errs, "string_type", at);
            None
        }
    }
}

fn strict_int(
    value: &Value,
    at: &[LocSeg],
    errs: &mut Errors,
    ge: Option<i64>,
    le: Option<i64>,
) -> Option<i64> {
    let Value::Integer(number) = value else {
        push(errs, "int_type", at);
        return None;
    };
    if le.is_some_and(|limit| *number > limit) {
        push(errs, "less_than_equal", at);
        return None;
    }
    if ge.is_some_and(|limit| *number < limit) {
        push(errs, "greater_than_equal", at);
        return None;
    }
    Some(*number)
}

fn positive(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<i64> {
    strict_int(value, at, errs, Some(1), None)
}

fn strict_bool(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<bool> {
    match value {
        Value::Boolean(flag) => Some(*flag),
        _ => {
            push(errs, "bool_type", at);
            None
        }
    }
}

fn str_list(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<Vec<String>> {
    let Value::Array(items) = value else {
        push(errs, "list_type", at);
        return None;
    };
    let mut out = Vec::with_capacity(items.len());
    let mut ok = true;
    for (index, item) in items.iter().enumerate() {
        match strict_str(item, &child(at, index), errs) {
            Some(text) => out.push(text),
            None => ok = false,
        }
    }
    ok.then_some(out)
}

fn stripped(text: &str) -> Option<String> {
    let value = py_strip(text);
    (!value.is_empty()).then(|| value.to_owned())
}

fn required<'a>(
    table: &'a Table,
    name: &str,
    at: &[LocSeg],
    errs: &mut Errors,
) -> Option<&'a Value> {
    let found = table.get(name);
    if found.is_none() {
        push(errs, "missing", &child(at, name));
    }
    found
}

fn forbid_extras(table: &Table, known: &[&str], at: &[LocSeg], errs: &mut Errors) {
    for key in table.keys() {
        if !known.contains(&key.as_str()) {
            push(errs, "extra_forbidden", &child(at, key));
        }
    }
}

/// A model field that must be a table. A non-table value is a `model_type` error.
fn model_table<'a>(value: &'a Value, at: &[LocSeg], errs: &mut Errors) -> Option<&'a Table> {
    match value {
        Value::Table(table) => Some(table),
        _ => {
            push(errs, "model_type", at);
            None
        }
    }
}

/// The `env` table of a target. The key and value checks run before the type check.
fn validate_env(value: &Value, at: &[LocSeg], errs: &mut Errors) -> IndexMap<String, String> {
    let mut env = IndexMap::new();
    let Value::Table(table) = value else {
        push(errs, "dict_type", at);
        return env;
    };
    for (key, item) in table {
        let code = if key.is_empty() {
            Some("env_key_empty")
        } else if key.contains('=') {
            Some("env_key_equals")
        } else if key.contains('\0') {
            Some("env_key_nul")
        } else if key.starts_with("REFRACT_ASK_") || key == "REFRACT_TOKEN" {
            Some("env_key_reserved")
        } else if let Value::String(text) = item {
            if text.contains('\0') {
                Some("env_value_nul")
            } else if text.contains("${") {
                Some("env_value_interpolation")
            } else {
                None
            }
        } else {
            None
        };
        if let Some(code) = code {
            push(errs, code, at);
            return env;
        }
    }
    let mut ok = true;
    for (key, item) in table {
        match strict_str(item, &child(at, key), errs) {
            Some(text) => {
                env.insert(key.clone(), text);
            }
            None => ok = false,
        }
    }
    if !ok {
        env.clear();
    }
    env
}

/// A list of globs. An empty or NUL glob fails before the type check.
fn validate_globs(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Vec<String> {
    if let Value::Array(items) = value {
        for item in items {
            if let Value::String(text) = item
                && (py_strip(text).is_empty() || text.contains('\0'))
            {
                push(errs, "exclude_glob", at);
                return Vec::new();
            }
        }
    }
    str_list(value, at, errs).unwrap_or_default()
}

// Retry, target, and profile entries

pub(crate) struct RetryFile {
    pub attempts: i64,
    pub codes: Vec<String>,
    pub patterns: Vec<String>,
}

fn validate_retry(value: &Value, at: &[LocSeg], errs: &mut Errors) -> RetryFile {
    let mut retry = RetryFile {
        attempts: 0,
        codes: Vec::new(),
        patterns: Vec::new(),
    };
    let Some(table) = model_table(value, at, errs) else {
        return retry;
    };
    if let Some(item) = table.get("attempts")
        && let Some(number) = strict_int(item, &child(at, "attempts"), errs, Some(0), None)
    {
        retry.attempts = number;
    }
    if let Some(item) = table.get("codes") {
        let at_codes = child(at, "codes");
        match item {
            Value::Array(codes) => {
                for (index, code) in codes.iter().enumerate() {
                    match code {
                        Value::String(text) if RETRY_CODES.contains(&text.as_str()) => {
                            retry.codes.push(text.clone());
                        }
                        _ => push(errs, "literal_error", &child(&at_codes, index)),
                    }
                }
            }
            _ => push(errs, "list_type", &at_codes),
        }
    }
    if let Some(item) = table.get("patterns") {
        let at_patterns = child(at, "patterns");
        match item {
            Value::Array(patterns) => {
                for (index, pattern) in patterns.iter().enumerate() {
                    let at_item = child(&at_patterns, index);
                    match pattern {
                        Value::String(text) if text.is_empty() => {
                            push(errs, "string_too_short", &at_item);
                        }
                        Value::String(text) => retry.patterns.push(text.clone()),
                        _ => push(errs, "string_type", &at_item),
                    }
                }
            }
            _ => push(errs, "list_type", &at_patterns),
        }
    }
    forbid_extras(table, &["attempts", "codes", "patterns"], at, errs);
    retry
}

pub(crate) struct TargetFile {
    pub id: String,
    pub backend: String,
    pub model: String,
    pub backend_profile: String,
    pub reasoning: String,
    pub system_prompt: String,
    pub args: Vec<String>,
    pub max_concurrency: i64,
    pub retry: RetryFile,
    pub env: IndexMap<String, String>,
}

const TARGET_KEYS: [&str; 10] = [
    "id",
    "backend",
    "model",
    "backend_profile",
    "reasoning",
    "system_prompt",
    "args",
    "max_concurrency",
    "retry",
    "env",
];

fn validate_target(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<TargetFile> {
    let table = model_table(value, at, errs)?;
    let mut target = TargetFile {
        id: String::new(),
        backend: String::new(),
        model: String::new(),
        backend_profile: String::new(),
        reasoning: String::new(),
        system_prompt: String::new(),
        args: Vec::new(),
        max_concurrency: 1,
        retry: RetryFile {
            attempts: 0,
            codes: Vec::new(),
            patterns: Vec::new(),
        },
        env: IndexMap::new(),
    };
    if let Some(item) = required(table, "id", at, errs) {
        let at_id = child(at, "id");
        if let Some(text) = strict_str(item, &at_id, errs) {
            match stripped(&text) {
                Some(id) => target.id = id,
                None => push(errs, "empty_string", &at_id),
            }
        }
    }
    // The args check reads the backend only when the backend itself passed.
    let mut backend_ok = None;
    if let Some(item) = required(table, "backend", at, errs) {
        match item {
            Value::String(text) if BACKEND_NAMES.contains(&text.as_str()) => {
                target.backend = text.clone();
                backend_ok = Some(text.as_str());
            }
            _ => push(errs, "literal_error", &child(at, "backend")),
        }
    }
    for (name, slot) in [
        ("model", &mut target.model),
        ("backend_profile", &mut target.backend_profile),
        ("reasoning", &mut target.reasoning),
        ("system_prompt", &mut target.system_prompt),
    ] {
        if let Some(item) = table.get(name)
            && let Some(text) = strict_str(item, &child(at, name), errs)
        {
            *slot = text;
        }
    }
    if let Some(item) = table.get("args") {
        let at_args = child(at, "args");
        if let Some(list) = str_list(item, &at_args, errs) {
            match args_violation(backend_ok.unwrap_or(""), &list) {
                Some(code) => push(errs, code, &at_args),
                None => target.args = list,
            }
        }
    }
    if let Some(item) = table.get("max_concurrency")
        && let Some(number) = positive(item, &child(at, "max_concurrency"), errs)
    {
        target.max_concurrency = number;
    }
    if let Some(item) = table.get("retry") {
        target.retry = validate_retry(item, &child(at, "retry"), errs);
    }
    if let Some(item) = table.get("env") {
        target.env = validate_env(item, &child(at, "env"), errs);
    }
    forbid_extras(table, &TARGET_KEYS, at, errs);
    Some(target)
}

/// One agent entry of a profile.
pub(crate) struct SelectionFile {
    pub targets: Vec<String>,
    pub timeout_s: i64,
    pub reasoning: String,
    /// The strategy, or `None` when the entry does not set it.
    pub strategy: Option<String>,
    pub weights: Option<Vec<(String, i64)>>,
}

const SELECTION_KEYS: [&str; 5] = ["targets", "timeout_s", "reasoning", "strategy", "weights"];

/// Check one entry. The location of each error is relative to the entry.
pub(crate) fn validate_selection(value: &Value) -> Result<SelectionFile, Vec<RawError>> {
    let mut errs = Errors::new();
    let shorthand;
    let table: &Table = match value {
        Value::String(_) | Value::Array(_) => {
            let items = match value {
                Value::Array(items) => items.clone(),
                other => vec![other.clone()],
            };
            let mut wrapped = Table::new();
            wrapped.insert("targets".to_owned(), Value::Array(items));
            shorthand = wrapped;
            &shorthand
        }
        Value::Table(table) => match table.get("targets") {
            Some(Value::String(text)) => {
                let mut wrapped = table.clone();
                wrapped.insert(
                    "targets".to_owned(),
                    Value::Array(vec![Value::String(text.clone())]),
                );
                shorthand = wrapped;
                &shorthand
            }
            _ => table,
        },
        _ => {
            push(&mut errs, "model_type", &[]);
            return Err(errs);
        }
    };
    let mut selection = SelectionFile {
        targets: Vec::new(),
        timeout_s: 0,
        reasoning: String::new(),
        strategy: None,
        weights: None,
    };
    let mut targets_ok = None;
    match table.get("targets") {
        None => push(&mut errs, "missing", &loc_slice!["targets"]),
        Some(item) => {
            if let Some(list) = str_list(item, &loc_slice!["targets"], &mut errs) {
                if list.is_empty() {
                    push(&mut errs, "too_short", &loc_slice!["targets"]);
                } else {
                    let list: Vec<String> =
                        list.iter().map(|text| py_strip(text).to_owned()).collect();
                    targets_ok = Some(list.clone());
                    selection.targets = list;
                }
            }
        }
    }
    if let Some(item) = table.get("timeout_s")
        && let Some(number) = strict_int(item, &loc_slice!["timeout_s"], &mut errs, Some(0), None)
    {
        selection.timeout_s = number;
    }
    if let Some(item) = table.get("reasoning")
        && let Some(text) = strict_str(item, &loc_slice!["reasoning"], &mut errs)
    {
        if !text.is_empty() && !is_reasoning_value(&text) {
            push(&mut errs, "invalid_reasoning", &loc_slice!["reasoning"]);
        } else {
            selection.reasoning = text;
        }
    }
    // The weights check reads the strategy and the targets only when they passed.
    let mut strategy_ok = Some(DEFAULT_STRATEGY.to_owned());
    if let Some(item) = table.get("strategy") {
        strategy_ok = None;
        if let Some(text) = strict_str(item, &loc_slice!["strategy"], &mut errs) {
            if ROUTE_STRATEGIES.contains(&text.as_str()) {
                strategy_ok = Some(text.clone());
                selection.strategy = Some(text);
            } else {
                push(&mut errs, "invalid_strategy", &loc_slice!["strategy"]);
            }
        }
    }
    if let Some(item) = table.get("weights") {
        let at = loc!["weights"];
        let mut weights = Vec::new();
        let valid = match item {
            Value::Table(map) => map.iter().all(|(key, weight)| match weight {
                Value::Integer(number) if *number >= 1 => {
                    weights.push((key.clone(), *number));
                    true
                }
                _ => false,
            }),
            _ => false,
        };
        if !valid {
            push(&mut errs, "invalid_weight", &at);
        } else if strategy_ok
            .as_deref()
            .is_some_and(|strategy| strategy != "weighted")
        {
            push(&mut errs, "weights_strategy_mismatch", &at);
        } else if targets_ok
            .as_ref()
            .is_some_and(|selected| weights.iter().any(|(key, _)| !selected.contains(key)))
        {
            push(&mut errs, "unknown_weight_target", &at);
        } else {
            selection.weights = Some(weights);
        }
    }
    forbid_extras(table, &SELECTION_KEYS, &[], &mut errs);
    if errs.is_empty() {
        Ok(selection)
    } else {
        Err(errs)
    }
}

/// One profile: the `extends` key and the agent entries, each checked on its own.
pub(crate) struct ProfileFile {
    pub extends: Option<String>,
    pub selections: IndexMap<String, SelectionFile>,
    /// Per agent key, the error code and the location below the profile.
    pub entry_errors: IndexMap<String, (&'static str, Loc)>,
}

impl ProfileFile {
    pub fn is_empty(&self) -> bool {
        self.extends.is_none() && self.selections.is_empty() && self.entry_errors.is_empty()
    }
}

fn validate_profile(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<ProfileFile> {
    let table = model_table(value, at, errs)?;
    let mut extends = None;
    let mut ok = true;
    if let Some(item) = table.get("extends") {
        let at_extends = child(at, "extends");
        match strict_str(item, &at_extends, errs) {
            Some(text) => match stripped(&text) {
                Some(parent) => extends = Some(parent),
                None => {
                    push(errs, "empty_string", &at_extends);
                    ok = false;
                }
            },
            None => ok = false,
        }
    }
    if !ok {
        return None;
    }
    let mut profile = ProfileFile {
        extends,
        selections: IndexMap::new(),
        entry_errors: IndexMap::new(),
    };
    for (key, entry) in table {
        if key == "extends" {
            continue;
        }
        if !is_valid_agent_name(key) {
            profile
                .entry_errors
                .insert(key.clone(), ("invalid_agent_name", loc![key]));
            continue;
        }
        match validate_selection(entry) {
            Ok(selection) => {
                profile.selections.insert(key.clone(), selection);
            }
            Err(found) => {
                let first = &found[0];
                let mut at_entry = loc![key];
                at_entry.extend(first.loc.iter().cloned());
                profile
                    .entry_errors
                    .insert(key.clone(), (first.code, at_entry));
            }
        }
    }
    Some(profile)
}

fn validate_profiles(
    value: &Value,
    at: &[LocSeg],
    errs: &mut Errors,
) -> Option<IndexMap<String, ProfileFile>> {
    let Value::Table(table) = value else {
        push(errs, "dict_type", at);
        return None;
    };
    let mut profiles = IndexMap::new();
    let mut ok = true;
    for (name, item) in table {
        match validate_profile(item, &child(at, name), errs) {
            Some(profile) => {
                profiles.insert(name.clone(), profile);
            }
            None => ok = false,
        }
    }
    if ok && profiles.is_empty() {
        push(errs, "too_short", at);
        return None;
    }
    ok.then_some(profiles)
}

// Sections

pub(crate) struct DaemonFile {
    pub host: String,
    pub port: i64,
    pub max_jobs: i64,
    pub default_profile: String,
    pub breaker_failure_threshold: i64,
    pub breaker_base_cooldown_s: i64,
    pub breaker_max_cooldown_s: i64,
    pub ask_timeout_s: i64,
    pub mcp_auth: bool,
    pub remote_access: bool,
    pub quota_threshold_percent: i64,
    pub quota_poll_interval_s: i64,
    pub default_strategy: String,
    pub session_ask_timeout_s: i64,
    pub host_job_lease_s: i64,
}

const DAEMON_KEYS: [&str; 15] = [
    "host",
    "port",
    "max_jobs",
    "default_profile",
    "breaker_failure_threshold",
    "breaker_base_cooldown_s",
    "breaker_max_cooldown_s",
    "ask_timeout_s",
    "mcp_auth",
    "remote_access",
    "quota_threshold_percent",
    "quota_poll_interval_s",
    "default_strategy",
    "session_ask_timeout_s",
    "host_job_lease_s",
];

fn validate_daemon(value: &Value, at: &[LocSeg], errs: &mut Errors) -> Option<DaemonFile> {
    let table = model_table(value, at, errs)?;
    let mut daemon = DaemonFile {
        host: "127.0.0.1".to_owned(),
        port: i64::from(DEFAULT_PORT),
        max_jobs: 4,
        default_profile: String::new(),
        breaker_failure_threshold: 3,
        breaker_base_cooldown_s: 60,
        breaker_max_cooldown_s: 900,
        ask_timeout_s: DEFAULT_ASK_TIMEOUT_S as i64,
        mcp_auth: false,
        remote_access: false,
        quota_threshold_percent: i64::from(DEFAULT_QUOTA_THRESHOLD_PERCENT),
        quota_poll_interval_s: DEFAULT_QUOTA_POLL_INTERVAL_S as i64,
        default_strategy: DEFAULT_STRATEGY.to_owned(),
        session_ask_timeout_s: DEFAULT_SESSION_ASK_TIMEOUT_S as i64,
        host_job_lease_s: DEFAULT_HOST_JOB_LEASE_S as i64,
    };
    if let Some(item) = table.get("host") {
        let name = child(at, "host");
        if let Some(text) = strict_str(item, &name, errs) {
            match stripped(&text) {
                Some(host) => daemon.host = host,
                None => push(errs, "empty_string", &name),
            }
        }
    }
    if let Some(item) = table.get("port")
        && let Some(number) = strict_int(item, &child(at, "port"), errs, Some(1), Some(65535))
    {
        daemon.port = number;
    }
    if let Some(item) = table.get("max_jobs")
        && let Some(number) = positive(item, &child(at, "max_jobs"), errs)
    {
        daemon.max_jobs = number;
    }
    if let Some(item) = required(table, "default_profile", at, errs) {
        let name = child(at, "default_profile");
        if let Some(text) = strict_str(item, &name, errs) {
            match stripped(&text) {
                Some(profile) => daemon.default_profile = profile,
                None => push(errs, "empty_string", &name),
            }
        }
    }
    if let Some(item) = table.get("breaker_failure_threshold")
        && let Some(number) = positive(item, &child(at, "breaker_failure_threshold"), errs)
    {
        daemon.breaker_failure_threshold = number;
    }
    // The order check reads the base cooldown only when the base passed.
    let mut base_known = Some(daemon.breaker_base_cooldown_s);
    if let Some(item) = table.get("breaker_base_cooldown_s") {
        base_known = positive(item, &child(at, "breaker_base_cooldown_s"), errs);
        if let Some(number) = base_known {
            daemon.breaker_base_cooldown_s = number;
        }
    }
    if let Some(item) = table.get("breaker_max_cooldown_s") {
        let name = child(at, "breaker_max_cooldown_s");
        if let Some(number) = positive(item, &name, errs) {
            if number < base_known.unwrap_or(0) {
                push(errs, "breaker_order", &name);
            } else {
                daemon.breaker_max_cooldown_s = number;
            }
        }
    }
    if let Some(item) = table.get("ask_timeout_s")
        && let Some(number) = positive(item, &child(at, "ask_timeout_s"), errs)
    {
        daemon.ask_timeout_s = number;
    }
    if let Some(item) = table.get("mcp_auth")
        && let Some(flag) = strict_bool(item, &child(at, "mcp_auth"), errs)
    {
        daemon.mcp_auth = flag;
    }
    if let Some(item) = table.get("remote_access")
        && let Some(flag) = strict_bool(item, &child(at, "remote_access"), errs)
    {
        daemon.remote_access = flag;
    }
    if let Some(item) = table.get("quota_threshold_percent")
        && let Some(number) = strict_int(
            item,
            &child(at, "quota_threshold_percent"),
            errs,
            Some(1),
            Some(100),
        )
    {
        daemon.quota_threshold_percent = number;
    }
    if let Some(item) = table.get("quota_poll_interval_s")
        && let Some(number) = positive(item, &child(at, "quota_poll_interval_s"), errs)
    {
        daemon.quota_poll_interval_s = number;
    }
    if let Some(item) = table.get("default_strategy") {
        match item {
            Value::String(text) if ROUTE_STRATEGIES.contains(&text.as_str()) => {
                daemon.default_strategy = text.clone();
            }
            _ => push(errs, "literal_error", &child(at, "default_strategy")),
        }
    }
    if let Some(item) = table.get("session_ask_timeout_s")
        && let Some(number) = strict_int(
            item,
            &child(at, "session_ask_timeout_s"),
            errs,
            Some(30),
            Some(3540),
        )
    {
        daemon.session_ask_timeout_s = number;
    }
    if let Some(item) = table.get("host_job_lease_s")
        && let Some(number) = positive(item, &child(at, "host_job_lease_s"), errs)
    {
        daemon.host_job_lease_s = number;
    }
    forbid_extras(table, &DAEMON_KEYS, at, errs);
    Some(daemon)
}

pub(crate) struct LoggingFile {
    pub level: String,
    /// The path text, or `None` when file logging is off.
    pub file: Option<String>,
    pub max_bytes: i64,
    pub backup_count: i64,
}

fn validate_logging(value: &Value, at: &[LocSeg], errs: &mut Errors) -> LoggingFile {
    let mut logging = LoggingFile {
        level: "INFO".to_owned(),
        file: Some("refract.log".to_owned()),
        max_bytes: 10 * 1024 * 1024,
        backup_count: 5,
    };
    let Some(table) = model_table(value, at, errs) else {
        return logging;
    };
    if let Some(item) = table.get("level") {
        let name = child(at, "level");
        if let Some(text) = strict_str(item, &name, errs) {
            let level = py_strip(&text).to_uppercase();
            if LOG_LEVELS.contains(&level.as_str()) {
                logging.level = level;
            } else {
                push(errs, "log_level", &name);
            }
        }
    }
    if let Some(item) = table.get("file") {
        match item {
            Value::Boolean(false) => logging.file = None,
            Value::String(text) => {
                logging.file = if is_log_file_disabled(text) {
                    None
                } else {
                    Some(text.clone())
                };
            }
            _ => push(errs, "log_file_type", &child(at, "file")),
        }
    }
    if let Some(item) = table.get("max_bytes")
        && let Some(number) = positive(item, &child(at, "max_bytes"), errs)
    {
        logging.max_bytes = number;
    }
    if let Some(item) = table.get("backup_count")
        && let Some(number) = strict_int(item, &child(at, "backup_count"), errs, Some(0), None)
    {
        logging.backup_count = number;
    }
    forbid_extras(
        table,
        &["level", "file", "max_bytes", "backup_count"],
        at,
        errs,
    );
    logging
}

fn validate_notifications(value: &Value, at: &[LocSeg], errs: &mut Errors) -> bool {
    let mut enabled = false;
    if let Some(table) = model_table(value, at, errs) {
        if let Some(item) = table.get("enabled")
            && let Some(flag) = strict_bool(item, &child(at, "enabled"), errs)
        {
            enabled = flag;
        }
        forbid_extras(table, &["enabled"], at, errs);
    }
    enabled
}

pub(crate) struct CheckpointFile {
    pub max_bytes: i64,
    pub max_file_bytes: i64,
    pub exclude: Vec<String>,
    pub patch_exclude: Vec<String>,
}

fn validate_checkpoint(value: &Value, at: &[LocSeg], errs: &mut Errors) -> CheckpointFile {
    let mut checkpoint = CheckpointFile {
        max_bytes: DEFAULT_CHECKPOINT_MAX_BYTES as i64,
        max_file_bytes: DEFAULT_CHECKPOINT_MAX_FILE_BYTES as i64,
        exclude: Vec::new(),
        patch_exclude: Vec::new(),
    };
    let Some(table) = model_table(value, at, errs) else {
        return checkpoint;
    };
    if let Some(item) = table.get("max_bytes")
        && let Some(number) = positive(item, &child(at, "max_bytes"), errs)
    {
        checkpoint.max_bytes = number;
    }
    if let Some(item) = table.get("max_file_bytes")
        && let Some(number) = positive(item, &child(at, "max_file_bytes"), errs)
    {
        checkpoint.max_file_bytes = number;
    }
    if let Some(item) = table.get("exclude") {
        checkpoint.exclude = validate_globs(item, &child(at, "exclude"), errs);
    }
    if let Some(item) = table.get("patch_exclude") {
        checkpoint.patch_exclude = validate_globs(item, &child(at, "patch_exclude"), errs);
    }
    forbid_extras(
        table,
        &["max_bytes", "max_file_bytes", "exclude", "patch_exclude"],
        at,
        errs,
    );
    checkpoint
}

/// The checkpoint overlay of a project: only the glob lists.
pub(crate) struct ProjectCheckpointFile {
    pub exclude: Vec<String>,
    pub patch_exclude: Vec<String>,
}

fn validate_project_checkpoint(
    value: &Value,
    at: &[LocSeg],
    errs: &mut Errors,
) -> ProjectCheckpointFile {
    let mut checkpoint = ProjectCheckpointFile {
        exclude: Vec::new(),
        patch_exclude: Vec::new(),
    };
    let Some(table) = model_table(value, at, errs) else {
        return checkpoint;
    };
    if let Some(item) = table.get("exclude") {
        checkpoint.exclude = validate_globs(item, &child(at, "exclude"), errs);
    }
    if let Some(item) = table.get("patch_exclude") {
        checkpoint.patch_exclude = validate_globs(item, &child(at, "patch_exclude"), errs);
    }
    forbid_extras(table, &["exclude", "patch_exclude"], at, errs);
    checkpoint
}

/// `schema_version` must be the integer 4. A boolean or a float is not accepted as 4.
fn check_schema_version(value: &Value, errs: &mut Errors) {
    if !matches!(value, Value::Integer(number) if *number == SCHEMA_VERSION) {
        push(errs, "literal_error", &loc_slice!["schema_version"]);
    }
}

/// The checked global config file.
pub(crate) struct ConfigFile {
    pub daemon: DaemonFile,
    pub logging: LoggingFile,
    pub notifications_enabled: bool,
    pub checkpoint: CheckpointFile,
    pub telegram_user_id: Option<i64>,
    pub targets: Vec<TargetFile>,
    pub profiles: IndexMap<String, ProfileFile>,
}

const CONFIG_KEYS: [&str; 8] = [
    "schema_version",
    "daemon",
    "logging",
    "notifications",
    "checkpoint",
    "telegram",
    "targets",
    "profiles",
];

/// Check a parsed global config. The error list holds every error in the order that the schema finds it.
pub(crate) fn validate_config(raw: &Table) -> Result<ConfigFile, Vec<RawError>> {
    let mut errs = Errors::new();
    let root: &[LocSeg] = &[];
    if let Some(item) = required(raw, "schema_version", root, &mut errs) {
        check_schema_version(item, &mut errs);
    }
    let daemon = required(raw, "daemon", root, &mut errs)
        .and_then(|item| validate_daemon(item, &loc_slice!["daemon"], &mut errs));
    let logging = raw
        .get("logging")
        .map(|item| validate_logging(item, &loc_slice!["logging"], &mut errs))
        .unwrap_or_else(|| {
            validate_logging(
                &Value::Table(Table::new()),
                &loc_slice!["logging"],
                &mut Errors::new(),
            )
        });
    let notifications_enabled = raw
        .get("notifications")
        .map(|item| validate_notifications(item, &loc_slice!["notifications"], &mut errs))
        .unwrap_or(false);
    let checkpoint = raw
        .get("checkpoint")
        .map(|item| validate_checkpoint(item, &loc_slice!["checkpoint"], &mut errs))
        .unwrap_or_else(|| {
            validate_checkpoint(
                &Value::Table(Table::new()),
                &loc_slice!["checkpoint"],
                &mut Errors::new(),
            )
        });
    let mut telegram_user_id = None;
    if let Some(item) = raw.get("telegram") {
        let at = loc!["telegram"];
        if let Some(table) = model_table(item, &at, &mut errs) {
            if let Some(id) = required(table, "user_id", &at, &mut errs) {
                telegram_user_id = positive(id, &child(&at, "user_id"), &mut errs);
            }
            forbid_extras(table, &["user_id"], &at, &mut errs);
        }
    }
    let mut targets = Vec::new();
    if let Some(item) = required(raw, "targets", root, &mut errs) {
        let at = loc!["targets"];
        match item {
            Value::Array(items) => {
                let mut ok = true;
                for (index, entry) in items.iter().enumerate() {
                    match validate_target(entry, &child(&at, index), &mut errs) {
                        Some(target) => targets.push(target),
                        None => ok = false,
                    }
                }
                if ok && items.is_empty() {
                    push(&mut errs, "too_short", &at);
                }
            }
            _ => push(&mut errs, "list_type", &at),
        }
    }
    let mut profiles = IndexMap::new();
    if let Some(item) = required(raw, "profiles", root, &mut errs) {
        profiles = validate_profiles(item, &loc_slice!["profiles"], &mut errs).unwrap_or_default();
    }
    forbid_extras(raw, &CONFIG_KEYS, root, &mut errs);
    match (errs.is_empty(), daemon) {
        (true, Some(daemon)) => Ok(ConfigFile {
            daemon,
            logging,
            notifications_enabled,
            checkpoint,
            telegram_user_id,
            targets,
            profiles,
        }),
        _ => Err(errs),
    }
}

/// A target override of a project: the id and the extra environment.
pub(crate) struct ProjectTargetFile {
    pub id: String,
    pub env: IndexMap<String, String>,
}

/// The checked project overlay.
pub(crate) struct ProjectConfigFile {
    pub targets: Option<Vec<ProjectTargetFile>>,
    pub profiles: Option<IndexMap<String, ProfileFile>>,
    pub checkpoint: Option<ProjectCheckpointFile>,
}

/// Check a parsed project overlay.
pub(crate) fn validate_project_config(raw: &Table) -> Result<ProjectConfigFile, Vec<RawError>> {
    let mut errs = Errors::new();
    let root: &[LocSeg] = &[];
    if let Some(item) = raw.get("schema_version") {
        check_schema_version(item, &mut errs);
    }
    let mut targets = None;
    if let Some(item) = raw.get("targets") {
        let at = loc!["targets"];
        match item {
            Value::Array(items) => {
                let mut found = Vec::new();
                for (index, entry) in items.iter().enumerate() {
                    let at_item = child(&at, index);
                    let Some(table) = model_table(entry, &at_item, &mut errs) else {
                        continue;
                    };
                    let mut id = String::new();
                    if let Some(value) = required(table, "id", &at_item, &mut errs) {
                        let at_id = child(&at_item, "id");
                        if let Some(text) = strict_str(value, &at_id, &mut errs) {
                            match stripped(&text) {
                                Some(clean) => id = clean,
                                None => push(&mut errs, "empty_string", &at_id),
                            }
                        }
                    }
                    let env = table
                        .get("env")
                        .map(|value| validate_env(value, &child(&at_item, "env"), &mut errs))
                        .unwrap_or_default();
                    forbid_extras(table, &["id", "env"], &at_item, &mut errs);
                    found.push(ProjectTargetFile { id, env });
                }
                targets = Some(found);
            }
            _ => push(&mut errs, "list_type", &at),
        }
    }
    let profiles = raw
        .get("profiles")
        .and_then(|item| validate_profiles(item, &loc_slice!["profiles"], &mut errs));
    let checkpoint = raw
        .get("checkpoint")
        .map(|item| validate_project_checkpoint(item, &loc_slice!["checkpoint"], &mut errs));
    forbid_extras(
        raw,
        &["schema_version", "targets", "profiles", "checkpoint"],
        root,
        &mut errs,
    );
    if errs.is_empty() {
        Ok(ProjectConfigFile {
            targets,
            profiles,
            checkpoint,
        })
    } else {
        Err(errs)
    }
}

/// The log file of a config: a relative path is below `home`.
pub fn log_path(file: Option<&str>, home: &Path) -> Option<PathBuf> {
    let candidate = crate::config::load::expand_user(Path::new(file?));
    Some(if candidate.is_absolute() {
        candidate
    } else {
        home.join(candidate)
    })
}
