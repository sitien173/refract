//! Port of `server/src/refract/config/inspection.py`: config source metadata and safe error reporting.
//!
//! Errors are classified by the error code and the location, never by message text. Messages and hints
//! come from fixed text, so no configuration value, prompt, or secret reaches health records or MCP errors.

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The longest config error text that health records keep.
pub const MAX_CONFIG_ERROR_LENGTH: usize = 512;

const TARGET_TEXT: [&str; 3] = ["model", "reasoning", "system_prompt"];
const TARGET_NUMBERS: [&str; 1] = ["max_concurrency"];
const TYPE_CODES: [&str; 9] = [
    "string_type",
    "int_type",
    "bool_type",
    "dict_type",
    "list_type",
    "model_type",
    "greater_than_equal",
    "less_than_equal",
    "string_too_short",
];
const DEFAULT_STRATEGY_MESSAGE: &str = "[daemon].default_strategy must be one of: \
quota-first, round-robin, quota-balanced, weighted, least-active";
const DEFAULT_HINT: &str = "Correct the value at this location in the config file.";
const SCHEMA_HINT: &str = "Add schema_version = 4 at the top level of the config file.";

/// The file layer that an issue belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The global config file.
    Global,
    /// The overlay file of a project.
    Project,
}

/// One segment of the location of an issue: a key or a list index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LocSeg {
    /// A table key.
    Key(String),
    /// A list index.
    Index(usize),
}

impl LocSeg {
    /// The key text, or `None` for an index.
    pub fn as_key(&self) -> Option<&str> {
        match self {
            LocSeg::Key(key) => Some(key),
            LocSeg::Index(_) => None,
        }
    }
}

impl From<&str> for LocSeg {
    fn from(key: &str) -> Self {
        LocSeg::Key(key.to_owned())
    }
}

impl From<&String> for LocSeg {
    fn from(key: &String) -> Self {
        LocSeg::Key(key.clone())
    }
}

impl From<String> for LocSeg {
    fn from(key: String) -> Self {
        LocSeg::Key(key)
    }
}

impl From<usize> for LocSeg {
    fn from(index: usize) -> Self {
        LocSeg::Index(index)
    }
}

impl From<&LocSeg> for LocSeg {
    fn from(seg: &LocSeg) -> Self {
        seg.clone()
    }
}

impl fmt::Display for LocSeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocSeg::Key(key) => f.write_str(key),
            LocSeg::Index(index) => write!(f, "{index}"),
        }
    }
}

/// The location of an issue inside a config file.
pub type Loc = Vec<LocSeg>;

/// Build a `Loc` from keys and indexes.
macro_rules! loc {
    ($($seg:expr),* $(,)?) => {
        vec![$($crate::config::inspection::LocSeg::from($seg)),*]
    };
}
pub(crate) use loc;

/// Build a fixed-size array of `LocSeg` for a call that takes a slice.
macro_rules! loc_slice {
    ($($seg:expr),* $(,)?) => {
        [$($crate::config::inspection::LocSeg::from($seg)),*]
    };
}
pub(crate) use loc_slice;

fn key_is(loc: &[LocSeg], index: usize, expected: &str) -> bool {
    loc.get(index).and_then(LocSeg::as_key) == Some(expected)
}

fn loc_has(loc: &[LocSeg], expected: &str) -> bool {
    loc.iter().any(|seg| seg.as_key() == Some(expected))
}

fn first_key(loc: &[LocSeg]) -> &str {
    loc.first().and_then(LocSeg::as_key).unwrap_or("")
}

fn last_text(loc: &[LocSeg]) -> String {
    loc.last().map(ToString::to_string).unwrap_or_default()
}

/// The location as dotted text, as the doctor report prints it.
pub fn loc_text(loc: &[LocSeg]) -> String {
    loc.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

/// One load error with its code, location, and safe text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigIssue {
    pub code: String,
    pub loc: Loc,
    pub msg: String,
    pub hint: String,
}

impl ConfigIssue {
    /// The JSON object that the CLI and MCP layers return.
    pub fn as_json(&self) -> Value {
        let loc: Vec<Value> = self
            .loc
            .iter()
            .map(|seg| match seg {
                LocSeg::Key(key) => json!(key),
                LocSeg::Index(index) => json!(index),
            })
            .collect();
        json!({"code": self.code, "loc": loc, "msg": self.msg, "hint": self.hint})
    }
}

fn fixed_message(code: &str) -> Option<&'static str> {
    Some(match code {
        "env_key_empty" => "Environment key cannot be empty",
        "env_key_equals" => "Environment key cannot contain '='",
        "env_key_nul" => "Environment key cannot contain NUL bytes",
        "env_key_reserved" => "Environment keys cannot use protected prefix",
        "env_value_nul" => "Environment values cannot contain NUL bytes",
        "env_value_interpolation" => {
            "Environment values cannot contain '${'; write the literal value"
        }
        "empty_profile" => "Profile declaration must declare extends or an agent",
        "invalid_agent_name" => "Profile key must be a valid agent name",
        "breaker_order" => "[daemon].breaker_max_cooldown_s must be >= breaker_base_cooldown_s",
        "log_level" => "Invalid logging level",
        "log_file_type" => "logging.file must be a path string or false",
        "args_nul" => "Target args cannot contain NUL bytes",
        "args_reserved_token" => "Target args cannot contain the reserved token",
        "args_workspace_override" => "Codex target args cannot override the workspace root",
        "unknown_default_profile" => "Unknown [daemon].default_profile",
        "duplicate_target" => "Target identifiers must be unique",
        "unknown_target" | "duplicate_selection_target" => "Profile agent has invalid targets",
        "invalid_reasoning" => "Profile agent has invalid reasoning",
        "invalid_strategy" => "Profile agent has invalid strategy",
        "invalid_weight" => "Profile agent has invalid weights",
        "unknown_weight_target" => "Profile agent weights reference an unselected target",
        "weights_strategy_mismatch" => "Profile agent weights require the weighted strategy",
        "unknown_parent" => "Profile extends unknown parent",
        "profile_cycle" => "Profile inheritance cycle",
        "project_unknown_target" => "Project config cannot add targets",
        "project_duplicate_target" => "Duplicate project target override",
        _ => return None,
    })
}

fn hint_for(code: &str) -> &'static str {
    match code {
        "missing" => "Add the required key.",
        "extra_forbidden" => "Remove the unknown key or correct its spelling.",
        "invalid_agent_name" => "Use lowercase letters, digits, and hyphens.",
        "invalid_reasoning" => "Use a supported lowercase reasoning level or leave it empty.",
        "invalid_strategy" => {
            "Use quota-first, round-robin, quota-balanced, weighted, or least-active, or omit strategy."
        }
        "invalid_weight" => "Use an integer of at least 1 for each target weight.",
        "unknown_weight_target" => "Use only target identifiers listed in targets.",
        "weights_strategy_mismatch" => "Set strategy to weighted or remove weights.",
        "literal_error" => "Use one of the supported values.",
        "toml_syntax" => "Fix the TOML syntax at the reported line and column.",
        "invalid_utf8" => "Save the config file as UTF-8.",
        "missing_file" => "Create the config file; see server/config.v4.toml for an example.",
        "unreadable_file" => "Check that the config file is readable.",
        _ => DEFAULT_HINT,
    }
}

fn extra_forbidden(loc: &[LocSeg], scope: Scope) -> String {
    let section = first_key(loc);
    if loc.len() == 1 {
        return match scope {
            Scope::Project => "Unsupported project config sections",
            Scope::Global => "Unsupported config sections",
        }
        .to_owned();
    }
    if section == "targets" {
        if scope == Scope::Project {
            return "Unsupported project target settings".to_owned();
        }
        return if loc.len() > 3 {
            "Target has invalid retry settings"
        } else {
            "Unsupported target settings"
        }
        .to_owned();
    }
    if section == "profiles" {
        return if loc.len() == 3 {
            "Unknown agent"
        } else {
            "Profile agent has unsupported settings"
        }
        .to_owned();
    }
    format!("Unsupported {section} settings")
}

fn missing(loc: &[LocSeg], scope: Scope) -> String {
    if loc == loc!["schema_version"].as_slice() {
        return "Missing required schema_version".to_owned();
    }
    if loc.len() == 1 {
        return format!("Missing required [{}] section", loc[0]);
    }
    if loc == loc!["daemon", "default_profile"].as_slice() {
        return "[daemon].default_profile must be set".to_owned();
    }
    if scope == Scope::Project && loc.last().and_then(LocSeg::as_key) == Some("id") {
        return "Project config cannot add targets".to_owned();
    }
    if key_is(loc, 0, "targets") {
        "Invalid target declaration"
    } else {
        "Missing required setting"
    }
    .to_owned()
}

fn literal(loc: &[LocSeg]) -> String {
    if loc == loc!["schema_version"].as_slice() {
        return "Unsupported schema_version; expected 4".to_owned();
    }
    if loc == loc!["daemon", "default_strategy"].as_slice() {
        return DEFAULT_STRATEGY_MESSAGE.to_owned();
    }
    if loc_has(loc, "codes") {
        return "Unknown retry code".to_owned();
    }
    if loc.last().and_then(LocSeg::as_key) == Some("backend") {
        "Invalid target declaration"
    } else {
        "Invalid configuration"
    }
    .to_owned()
}

fn empty_string(loc: &[LocSeg]) -> String {
    match last_text(loc).as_str() {
        "default_profile" => "[daemon].default_profile must be set",
        "host" => "[daemon].host must be a non-empty string",
        "extends" => "Profile declaration must use a non-empty string",
        _ => "Invalid target declaration",
    }
    .to_owned()
}

fn too_short(loc: &[LocSeg]) -> String {
    if loc == loc!["targets"].as_slice() {
        "[targets] must contain at least one target"
    } else if loc == loc!["profiles"].as_slice() {
        "[profiles] must contain at least one profile"
    } else {
        "Profile agent has invalid targets"
    }
    .to_owned()
}

fn target_type(loc: &[LocSeg]) -> String {
    let tail = loc.last().and_then(LocSeg::as_key).unwrap_or("");
    if loc.len() == 2 {
        return "Each target must be a TOML table".to_owned();
    }
    if loc_has(loc, "env") {
        return if tail == "env" {
            "Target env must be a TOML table"
        } else {
            "Environment values must be strings"
        }
        .to_owned();
    }
    if loc_has(loc, "args") {
        return "Target args must be a list of strings".to_owned();
    }
    if loc_has(loc, "retry") {
        return "Target has invalid retry settings".to_owned();
    }
    if TARGET_NUMBERS.contains(&tail) {
        return "Target setting must be a positive integer".to_owned();
    }
    if tail == "backend_profile" {
        return "Target backend_profile must be a string".to_owned();
    }
    if TARGET_TEXT.contains(&tail) {
        return "Target settings must be strings".to_owned();
    }
    "Invalid target declaration".to_owned()
}

fn profile_type(loc: &[LocSeg]) -> String {
    if loc.len() == 1 {
        return "[profiles] must contain at least one profile".to_owned();
    }
    if loc.len() == 2 {
        return "Profile declaration must declare extends or an agent".to_owned();
    }
    if key_is(loc, 2, "extends") {
        return "Profile declaration must use a non-empty string".to_owned();
    }
    match loc.last() {
        Some(LocSeg::Key(key)) if key == "timeout_s" => "timeout_s must be a non-negative integer",
        Some(LocSeg::Key(key)) if key == "reasoning" => "Profile agent reasoning must be a string",
        Some(LocSeg::Key(key)) if key == "strategy" => "Profile agent strategy must be a string",
        Some(LocSeg::Index(_)) => "Profile agent targets must contain only strings",
        _ => "Profile agent has invalid targets",
    }
    .to_owned()
}

fn section_type(loc: &[LocSeg], code: &str) -> String {
    let section = first_key(loc);
    let tail = last_text(loc);
    if loc.len() == 1 {
        return format!("[{section}] must be a TOML table");
    }
    if section == "notifications" {
        return "notifications.enabled must be true or false".to_owned();
    }
    if section == "logging" {
        if tail == "level" {
            return "Invalid logging level".to_owned();
        }
        if code == "greater_than_equal" {
            let minimum = if tail == "max_bytes" { 1 } else { 0 };
            return format!("logging.{tail} must be at least {minimum}");
        }
        return "Logging retention settings must be integers".to_owned();
    }
    if code == "less_than_equal" && tail == "port" {
        return "[daemon].port must not exceed 65535".to_owned();
    }
    if tail == "quota_threshold_percent" {
        return "[daemon].quota_threshold_percent must be an integer from 1 to 100".to_owned();
    }
    if loc == loc!["daemon", "default_strategy"].as_slice() {
        return DEFAULT_STRATEGY_MESSAGE.to_owned();
    }
    if tail == "host" || tail == "default_profile" {
        return format!("[daemon].{tail} must be a non-empty string");
    }
    if tail == "mcp_auth" || tail == "remote_access" {
        return format!("[daemon].{tail} must be true or false");
    }
    "Configuration setting must be a positive integer".to_owned()
}

fn type_error(code: &str, loc: &[LocSeg]) -> String {
    if loc.is_empty() {
        return "Invalid configuration".to_owned();
    }
    if loc == loc!["schema_version"].as_slice() {
        return "Unsupported schema_version; expected 4".to_owned();
    }
    if loc == loc!["targets"].as_slice() {
        return "[targets] must be a TOML array of tables".to_owned();
    }
    match first_key(loc) {
        "targets" => target_type(loc),
        "profiles" => profile_type(loc),
        "daemon" | "logging" | "notifications" => section_type(loc, code),
        _ => "Invalid configuration".to_owned(),
    }
}

/// The safe message and fix hint for one error code and location.
pub fn describe(code: &str, loc: &[LocSeg], scope: Scope) -> (String, String) {
    let message = if let Some(fixed) = fixed_message(code) {
        fixed.to_owned()
    } else {
        match code {
            "extra_forbidden" => extra_forbidden(loc, scope),
            "missing" => missing(loc, scope),
            "literal_error" => literal(loc),
            "empty_string" => empty_string(loc),
            "too_short" => too_short(loc),
            _ if TYPE_CODES.contains(&code) => type_error(code, loc),
            _ => "Invalid configuration".to_owned(),
        }
    };
    if loc == loc!["schema_version"].as_slice() && (code == "missing" || code == "literal_error") {
        return (message, SCHEMA_HINT.to_owned());
    }
    (message, hint_for(code).to_owned())
}

/// Build an issue. `msg` overrides the text for source-level errors.
pub fn make_issue(code: &str, loc: Loc, scope: Scope, msg: Option<String>) -> ConfigIssue {
    let (message, hint) = describe(code, &loc, scope);
    ConfigIssue {
        code: code.to_owned(),
        loc,
        msg: msg.unwrap_or(message),
        hint,
    }
}

/// One validation error before it becomes an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawError {
    pub code: &'static str,
    pub loc: Loc,
}

/// Convert validation errors without reading any input value.
pub fn issues_from_errors(errors: &[RawError], scope: Scope) -> Vec<ConfigIssue> {
    errors
        .iter()
        .map(|error| make_issue(error.code, error.loc.clone(), scope, None))
        .collect()
}

/// Convert days since 1970-01-01 to a civil date.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// The broken-down UTC time of a Unix time in seconds.
pub(crate) fn utc_parts(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, rest / 3600, rest % 3600 / 60, rest % 60)
}

/// Format a UTC time like Python `datetime.isoformat()`: the fraction is left out when it is zero.
pub fn iso_utc(secs: i64, micros: u32) -> String {
    let (year, month, day, hour, minute, second) = utc_parts(secs);
    let fraction = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{fraction}+00:00")
}

fn iso_from_system_time(time: SystemTime) -> String {
    let (mut secs, nanos) = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => (after.as_secs() as i64, after.subsec_nanos()),
        Err(before) => {
            let before = before.duration();
            let (secs, nanos) = (before.as_secs() as i64, before.subsec_nanos());
            if nanos == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - nanos)
            }
        }
    };
    let mut micros = (nanos + 500) / 1000;
    if micros == 1_000_000 {
        micros = 0;
        secs += 1;
    }
    iso_utc(secs, micros)
}

/// The current UTC time as an ISO 8601 text.
pub fn utc_now() -> String {
    iso_from_system_time(SystemTime::now())
}

/// The full lowercase SHA-256 digest of `data`.
pub fn sha256_bytes(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// Lowercase hexadecimal text of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// An ISO timestamp of the modification time for display. It is not revision identity.
pub fn modification_time(path: &Path) -> String {
    std::fs::metadata(path)
        .and_then(|info| info.modified())
        .map(iso_from_system_time)
        .unwrap_or_default()
}

/// Keep health evidence useful without retaining tracebacks or payloads.
pub fn bound_error(error: &str) -> String {
    let value = error.replace('\0', "");
    if value.chars().count() > MAX_CONFIG_ERROR_LENGTH {
        let kept: String = value.chars().take(MAX_CONFIG_ERROR_LENGTH - 3).collect();
        return format!("{kept}...");
    }
    value
}

/// The one byte buffer and metadata that one load attempt uses.
#[derive(Clone, PartialEq, Eq)]
pub struct ConfigSource {
    pub path: PathBuf,
    pub data: Vec<u8>,
    pub revision: String,
    pub modification_time: String,
    pub loaded_at: String,
}

impl fmt::Debug for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The bytes can hold secrets, so the debug text leaves them out.
        f.debug_struct("ConfigSource")
            .field("path", &self.path)
            .field("bytes", &self.data.len())
            .field("revision", &self.revision)
            .field("modification_time", &self.modification_time)
            .field("loaded_at", &self.loaded_at)
            .finish()
    }
}

/// Read a source once and calculate its identity from those exact bytes.
pub fn read_config_source(path: &Path) -> std::io::Result<ConfigSource> {
    let data = std::fs::read(path)?;
    Ok(ConfigSource {
        path: path.to_owned(),
        revision: sha256_bytes(&data),
        modification_time: modification_time(path),
        loaded_at: utc_now(),
        data,
    })
}

/// The data of a `ConfigError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigErrorData {
    pub issues: Vec<ConfigIssue>,
    pub path: PathBuf,
    pub revision: String,
    pub modification_time: String,
    pub attempted_at: String,
    message: String,
}

/// A user-safe configuration error with its issues and the health data of its source. The data sits behind
/// a box, so a `Result` that holds this error stays small.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError(Box<ConfigErrorData>);

/// The name that the Python port uses for `ConfigError`.
pub type ConfigurationLoadError = ConfigError;

impl std::ops::Deref for ConfigError {
    type Target = ConfigErrorData;

    fn deref(&self) -> &ConfigErrorData {
        &self.0
    }
}

impl ConfigError {
    /// An error from issues. An empty `attempted_at` becomes the current time.
    pub fn new(
        issues: Vec<ConfigIssue>,
        path: impl Into<PathBuf>,
        revision: impl Into<String>,
        modification_time: impl Into<String>,
        attempted_at: impl Into<String>,
    ) -> Self {
        let mut unique: Vec<&str> = Vec::new();
        for issue in &issues {
            if !unique.contains(&issue.msg.as_str()) {
                unique.push(&issue.msg);
            }
        }
        let message = bound_error(&unique.join("; "));
        let attempted_at = attempted_at.into();
        Self(Box::new(ConfigErrorData {
            issues,
            path: path.into(),
            revision: revision.into(),
            modification_time: modification_time.into(),
            attempted_at: if attempted_at.is_empty() {
                utc_now()
            } else {
                attempted_at
            },
            message,
        }))
    }

    /// The safe text of the error.
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// The `config_invalid` error object that the CLI and MCP layers share.
    pub fn payload(&self) -> Value {
        let errors: Vec<Value> = self.0.issues.iter().map(ConfigIssue::as_json).collect();
        json!({"code": "config_invalid", "errors": errors})
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)
    }
}

impl std::error::Error for ConfigError {}

/// The safe text of a load error, or a generic text for any other error.
pub fn sanitize_config_error(error: &(dyn Any + 'static)) -> String {
    match error.downcast_ref::<ConfigError>() {
        Some(error) => error.message().to_owned(),
        None => "Invalid configuration".to_owned(),
    }
}

/// The next action that the CLI shows for a load error.
pub fn config_error_action(error: &ConfigError) -> String {
    let sections: Vec<String> = error
        .issues
        .iter()
        .filter(|issue| issue.code == "extra_forbidden" && issue.loc.len() == 1)
        .filter_map(|issue| issue.loc[0].as_key())
        .filter(|name| {
            (1..=80).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        .map(|name| format!("[{name}]"))
        .collect();
    let detail = if sections.is_empty() {
        String::new()
    } else {
        format!(" Remove or correct {}.", sections.join(", "))
    };
    format!(
        "Fix the configuration in {}.{detail}",
        as_posix(&error.path)
    )
}

/// The path with forward slashes, like Python `Path.as_posix()`.
pub fn as_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Translations of the cases of `server/tests/test_config_inspection.py`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{load_err, pair, pairs, plain, tmp, with_daemon};

    fn sanitized(code: &str, at: Loc, scope: Scope) -> String {
        let issue = make_issue(code, at, scope, None);
        let error = ConfigError::new(vec![issue], "config.toml", "", "", "");
        sanitize_config_error(&error)
    }

    #[test]
    fn revision_hashes_exact_source_bytes() {
        let dir = tmp();
        let raw = plain().replace('\n', "\r\n").into_bytes();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, &raw).unwrap();
        let config = crate::config::load_config_at(&path, dir.path()).unwrap();
        assert_eq!(sha256_bytes(&raw), config.config_revision);
        assert_eq!(config.config_revision, hex_sha256_reference(&raw));
    }

    /// A second SHA-256 of the bytes through the digest crate, so that the test does not trust one helper twice.
    fn hex_sha256_reference(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn invalid_utf8_uses_configuration_error_contract() {
        let dir = tmp();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"[daemon]\n\xff").unwrap();
        let error = crate::config::load_config_at(&path, dir.path()).unwrap_err();
        assert!(
            error.message().contains("Invalid config file"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn sanitizer_ignores_message_text_of_plain_errors() {
        let plain_error = String::from("Unknown target: 'SECRET_TARGET'");
        assert_eq!(sanitize_config_error(&plain_error), "Invalid configuration");
    }

    #[test]
    fn sanitizer_does_not_passthrough_configuration_identifiers() {
        let cases = [
            (
                "extra_forbidden",
                loc!["profiles", "SECRET_PROFILE", "SECRET_WORKFLOW"],
                "Unknown agent",
            ),
            (
                "profile_cycle",
                loc!["profiles", "SECRET_PROFILE"],
                "Profile inheritance cycle",
            ),
            (
                "unknown_parent",
                loc!["profiles", "SECRET_PROFILE", "extends"],
                "Profile extends unknown parent",
            ),
        ];
        for (code, at, expected) in cases {
            let text = sanitized(code, at, Scope::Global);
            assert_eq!(text, expected);
            assert!(!text.contains("SECRET_"));
        }
    }

    #[test]
    fn sanitizer_preserves_only_parser_location_evidence() {
        let dir = tmp();
        let error = load_err(dir.path(), "[daemon]\nSECRET_VALUE\n");
        let text = sanitize_config_error(&error);
        assert!(
            text.starts_with("Invalid TOML syntax (at line 2, column "),
            "{text}"
        );
        assert!(!text.contains("SECRET_VALUE"));
        assert_eq!(error.issues[0].code, "toml_syntax");
    }

    #[test]
    fn missing_source_has_empty_revision() {
        let dir = tmp();
        let error = crate::config::load_config_at(&dir.path().join("missing.toml"), dir.path())
            .unwrap_err();
        assert_eq!(error.revision, "");
    }

    #[test]
    fn sanitizer_does_not_expose_retry_settings() {
        let cases = [
            (
                "extra_forbidden",
                loc!["targets", 0usize, "retry", "SECRET_FIELD"],
                "Target has invalid retry settings",
            ),
            (
                "extra_forbidden",
                loc!["targets", 0usize, "SECRET_FIELD"],
                "Unsupported target settings",
            ),
        ];
        for (code, at, expected) in cases {
            let text = sanitized(code, at, Scope::Global);
            assert_eq!(text, expected);
            assert!(!text.contains("SECRET_"));
        }
    }

    #[test]
    fn sanitizer_does_not_expose_environment_details() {
        let cases = [
            (
                "dict_type",
                loc!["targets", 0usize, "env"],
                Scope::Global,
                "Target env must be a TOML table",
            ),
            (
                "string_type",
                loc!["targets", 0usize, "env", "SECRET_TARGET"],
                Scope::Global,
                "Environment values must be strings",
            ),
            (
                "env_value_nul",
                loc!["targets", 0usize, "env", "SECRET_TARGET"],
                Scope::Global,
                "Environment values cannot contain NUL bytes",
            ),
            (
                "env_key_empty",
                loc!["targets", 0usize, "env"],
                Scope::Global,
                "Environment key cannot be empty",
            ),
            (
                "env_key_equals",
                loc!["targets", 0usize, "env"],
                Scope::Global,
                "Environment key cannot contain '='",
            ),
            (
                "env_key_nul",
                loc!["targets", 0usize, "env"],
                Scope::Global,
                "Environment key cannot contain NUL bytes",
            ),
            (
                "env_key_reserved",
                loc!["targets", 0usize, "env"],
                Scope::Global,
                "Environment keys cannot use protected prefix",
            ),
            (
                "extra_forbidden",
                loc!["targets", 0usize, "SECRET_FIELD"],
                Scope::Project,
                "Unsupported project target settings",
            ),
            (
                "project_unknown_target",
                loc!["targets", 0usize],
                Scope::Project,
                "Project config cannot add targets",
            ),
            (
                "project_duplicate_target",
                loc!["targets", 0usize],
                Scope::Project,
                "Duplicate project target override",
            ),
            (
                "unknown_target",
                loc!["profiles", "SECRET_PROFILE", "worker", "targets", 0usize],
                Scope::Global,
                "Profile agent has invalid targets",
            ),
        ];
        for (code, at, scope, expected) in cases {
            let text = sanitized(code, at, scope);
            assert_eq!(text, expected);
            assert!(!text.contains("SECRET_"));
        }
    }

    #[test]
    fn missing_schema_version_message_says_how_to_fix() {
        let dir = tmp();
        let error = load_err(dir.path(), &plain().replace("schema_version = 4\n", ""));
        let issue = &error.issues[0];
        assert_eq!(
            (issue.code.as_str(), loc_text(&issue.loc)),
            ("missing", "schema_version".to_owned())
        );
        assert!(issue.hint.contains("schema_version = 4"));
    }

    #[test]
    fn daemon_range_errors_distinguish_port_and_quota_threshold_percent() {
        let dir = tmp();
        let high = load_err(
            dir.path(),
            &with_daemon(&plain(), "quota_threshold_percent = 101"),
        );
        assert_eq!(
            pairs(&high)[0],
            pair("less_than_equal", "daemon.quota_threshold_percent")
        );
        assert!(high.message().contains("quota_threshold_percent"));
        assert!(!high.message().contains("port"));

        let low = load_err(
            dir.path(),
            &with_daemon(&plain(), "quota_threshold_percent = 0"),
        );
        assert_eq!(
            pairs(&low)[0],
            pair("greater_than_equal", "daemon.quota_threshold_percent")
        );
        assert!(low.message().contains("quota_threshold_percent"));

        let port = load_err(dir.path(), &with_daemon(&plain(), "port = 70000"));
        assert_eq!(pairs(&port)[0], pair("less_than_equal", "daemon.port"));
        assert_eq!(port.message(), "[daemon].port must not exceed 65535");
    }

    #[test]
    fn config_source_debug_leaves_out_the_bytes() {
        let dir = tmp();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "SECRET_BYTES").unwrap();
        let source = read_config_source(&path).unwrap();
        assert!(!format!("{source:?}").contains("SECRET_BYTES"));
        assert_eq!(source.revision, sha256_bytes(b"SECRET_BYTES"));
    }
}
