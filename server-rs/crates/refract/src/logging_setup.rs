//! Port of `server/src/refract/logging_setup.py`: production logging configuration for Refract.
//!
//! The Python module owns one rotating private log file for the `refract` logger tree. This port does the
//! same through `tracing`. A `tracing_subscriber::Layer` formats each event of a `refract` target as one
//! text line, redacts secrets, adds the correlation fields of the enclosing `log_context` spans, and writes
//! the line to a size-rotating file with private permissions, or to stderr when the file is unavailable.
//!
//! Differences from Python, all forced by the `tracing` data model:
//!
//! - A target is the logger name. `::` in a target prints as `.`. Only `refract`, `refract.*`, and
//!   `refract::*` targets are written, like the Python `refract` logger tree.
//! - `tracing` has no CRITICAL level. An ERROR event with the field `critical = true` is a CRITICAL record.
//! - The Python `exc_info` traceback has no equivalent. An event field named `exception` is printed on the
//!   lines after the message, redacted, in the place of the traceback.
//! - `log_context` is a span with the fields `request_id`, `project_id`, `job_id`, `stage_id`, and
//!   `target_id`. The innermost span that sets a field wins. An event field of the same name wins over the
//!   span.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, Layered, SubscriberExt};
use tracing_subscriber::registry::{LookupSpan, Registry};

use crate::config::inspection::utc_parts;
use crate::config::load::{expand_user, py_repr, refract_home};
use crate::config::models::{LoggingConfig, py_strip};

/// The correlation fields that `log_context` binds.
pub const CONTEXT_FIELDS: [&str; 5] = [
    "request_id",
    "project_id",
    "job_id",
    "stage_id",
    "target_id",
];

const LOG_FILE_DISABLED: [&str; 5] = ["false", "", "none", "off", "-"];
const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_BACKUP_COUNT: u64 = 5;
const REDACTED: &str = "[REDACTED]";
/// The name of the logger of the application, which is the root of every `refract` target.
const ROOT_TARGET: &str = "refract";

/// True when `value` is a sentinel that turns file logging off.
pub fn is_log_file_disabled(value: &str) -> bool {
    let lowered = py_strip(value).to_lowercase();
    LOG_FILE_DISABLED.contains(&lowered.as_str())
}

/// The error of the logging setup. The text of `Invalid` is the Python message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoggingError {
    /// A level, size, or count that is not valid.
    Invalid(String),
    /// Another global `tracing` subscriber is already set.
    SubscriberAlreadySet,
}

impl fmt::Display for LoggingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoggingError::Invalid(message) => f.write_str(message),
            LoggingError::SubscriberAlreadySet => {
                f.write_str("A global tracing subscriber is already set")
            }
        }
    }
}

impl std::error::Error for LoggingError {}

/// The logging settings after the environment, the overrides, and the config are merged and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLoggingConfig {
    pub level: String,
    pub file: Option<PathBuf>,
    pub max_bytes: u64,
    pub backup_count: u64,
}

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn environment_value(env: Env<'_>, name: &str) -> Option<String> {
    env(name).filter(|value| !py_strip(value).is_empty())
}

fn refract_home_with(env: Env<'_>) -> PathBuf {
    match environment_value(env, "REFRACT_HOME") {
        Some(value) => expand_user(Path::new(&value)),
        None => refract_home(),
    }
}

fn log_file_override(env: Env<'_>, value: &str) -> Option<PathBuf> {
    if is_log_file_disabled(value) {
        return None;
    }
    let candidate = expand_user(Path::new(value));
    Some(if candidate.is_absolute() {
        candidate
    } else {
        refract_home_with(env).join(candidate)
    })
}

/// Parse text like Python `int()`: surrounding space, a sign, and single underscores between digits.
fn py_int(text: &str) -> Option<i128> {
    let trimmed = py_strip(text);
    let (negative, digits) = match trimmed.as_bytes().first()? {
        b'-' => (true, &trimmed[1..]),
        b'+' => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    if !clean.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = clean.parse::<i128>().unwrap_or(i128::MAX);
    Some(if negative { -value } else { value })
}

fn integer(value: &str, name: &str, minimum: i128) -> Result<u64, LoggingError> {
    let parsed =
        py_int(value).ok_or_else(|| LoggingError::Invalid(format!("{name} must be an integer")))?;
    if parsed < minimum {
        return Err(LoggingError::Invalid(format!(
            "{name} must be at least {minimum}"
        )));
    }
    Ok(u64::try_from(parsed).unwrap_or(u64::MAX))
}

/// The level names that Python `logging.getLevelNamesMapping()` knows, with their numbers. `NOTSET` is the
/// level of the parent logger, which is the root logger at WARNING.
fn level_number(name: &str) -> Option<u8> {
    Some(match name {
        "CRITICAL" | "FATAL" => 50,
        "ERROR" => 40,
        "WARN" | "WARNING" | "NOTSET" => 30,
        "INFO" => 20,
        "DEBUG" => 10,
        _ => return None,
    })
}

/// Resolve overrides before environment variables and configuration.
///
/// `overrides` holds the CLI values by variable name, such as `REFRACT_LOG_FILE`. An empty value is no value.
pub fn resolve_config(
    options: Option<&LoggingConfig>,
    overrides: Option<&HashMap<String, String>>,
) -> Result<ResolvedLoggingConfig, LoggingError> {
    resolve_config_with(options, overrides, &process_env)
}

fn resolve_config_with(
    options: Option<&LoggingConfig>,
    overrides: Option<&HashMap<String, String>>,
    env: Env<'_>,
) -> Result<ResolvedLoggingConfig, LoggingError> {
    let option = |name: &str| -> Option<String> {
        match overrides {
            Some(found) if found.contains_key(name) => Some(found[name].clone()),
            _ => environment_value(env, name),
        }
    };
    let (mut level, mut file, mut max_bytes, mut backup_count) = match options {
        Some(found) => (
            found.level.clone(),
            found.file.clone(),
            found.max_bytes,
            found.backup_count,
        ),
        None => (
            "INFO".to_owned(),
            Some(refract_home_with(env).join("refract.log")),
            DEFAULT_MAX_BYTES,
            DEFAULT_BACKUP_COUNT,
        ),
    };
    if let Some(value) = option("REFRACT_LOG_LEVEL").filter(|value| !value.is_empty()) {
        level = value;
    }
    if let Some(value) = option("REFRACT_LOG_FILE").filter(|value| !value.is_empty()) {
        file = log_file_override(env, &value);
    }
    if let Some(value) = option("REFRACT_LOG_MAX_BYTES").filter(|value| !value.is_empty()) {
        max_bytes = integer(&value, "REFRACT_LOG_MAX_BYTES", 1)?;
    }
    if let Some(value) = option("REFRACT_LOG_BACKUP_COUNT").filter(|value| !value.is_empty()) {
        backup_count = integer(&value, "REFRACT_LOG_BACKUP_COUNT", 0)?;
    }
    resolved_logging_config(&level, file, max_bytes, backup_count)
}

fn resolved_logging_config(
    level: &str,
    file: Option<PathBuf>,
    max_bytes: u64,
    backup_count: u64,
) -> Result<ResolvedLoggingConfig, LoggingError> {
    let resolved_level = py_strip(level).to_uppercase();
    if level_number(&resolved_level).is_none() {
        return Err(LoggingError::Invalid(format!(
            "Invalid logging level: {}",
            py_repr(level)
        )));
    }
    Ok(ResolvedLoggingConfig {
        level: resolved_level,
        file: file.map(|path| expand_user(&path)),
        max_bytes: max_bytes.max(1),
        backup_count,
    })
}

// Redaction

static SECRET_PATTERNS: LazyLock<[(Regex, bool); 3]> = LazyLock::new(|| {
    // The first and third pattern replace the whole match. The second keeps the key and the separator.
    [
        (Regex::new(r"(?i)(bearer[\s\x1c-\x1f]+)[a-z0-9._~+/=-]+").unwrap(), false),
        (
            Regex::new(
                r"(?i)((?:api[_-]?key|token|password|secret|authorization)[\s\x1c-\x1f]*[:=][\s\x1c-\x1f]*)([^\s\x1c-\x1f,;]+)",
            )
            .unwrap(),
            true,
        ),
        (Regex::new(r"\b(sk-[A-Za-z0-9_-]{12,})\b").unwrap(), false),
    ]
});

static SENSITIVE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:authorization|cookie|password|passwd|secret|token|api[_-]?key|credential)")
        .unwrap()
});

/// Replace bearer tokens, key and value pairs of secrets, and API keys in `value`.
pub fn redact_text(value: &str) -> String {
    let mut redacted = value.to_owned();
    for (pattern, keeps_key) in SECRET_PATTERNS.iter() {
        let replacement = if *keeps_key {
            "${1}[REDACTED]"
        } else {
            REDACTED
        };
        redacted = pattern.replace_all(&redacted, replacement).into_owned();
    }
    redacted
}

/// True when a field name can hold a secret.
pub fn is_sensitive_key(key: &str) -> bool {
    !key.is_empty() && SENSITIVE_KEY.is_match(key)
}

/// A copy of `value` that is safe to log: a sensitive key hides its value, and text is redacted.
pub fn safe_value(value: &Value, key: &str) -> Value {
    if is_sensitive_key(key) {
        return Value::String(REDACTED.to_owned());
    }
    match value {
        Value::String(text) => Value::String(redact_text(text)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| safe_value(item, "")).collect())
        }
        Value::Object(map) => {
            let safe: Map<String, Value> = map
                .iter()
                .map(|(name, item)| (name.clone(), safe_value(item, name)))
                .collect();
            Value::Object(safe)
        }
        other => other.clone(),
    }
}

// Records and the text format

/// One log record after the fields of an event are read.
#[derive(Clone, Debug, Default)]
struct Rec {
    /// The Python level number: 10, 20, 30, 40, or 50.
    level_no: u8,
    name: String,
    message: String,
    exception: Option<String>,
    /// The event fields that name a correlation field. An empty value is printed as nothing.
    fields: HashMap<&'static str, String>,
    progress_token_present: Option<bool>,
}

fn level_name(level_no: u8) -> &'static str {
    match level_no {
        50 => "CRITICAL",
        40 => "ERROR",
        30 => "WARNING",
        20 => "INFO",
        10 => "DEBUG",
        _ => "NOTSET",
    }
}

fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Format one record like the Python text formatter. `context` holds the values of the enclosing spans.
fn format_record(
    secs: i64,
    millis: u32,
    record: &Rec,
    context: &HashMap<&'static str, String>,
) -> String {
    let (year, month, day, hour, minute, second) = utc_parts(secs);
    let mut text = format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z {} {}: {}",
        level_name(record.level_no),
        record.name,
        redact_text(&record.message),
    );
    if let Some(exception) = &record.exception {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&redact_text(exception));
    }
    let mut parts: Vec<String> = Vec::new();
    for field in CONTEXT_FIELDS {
        let value = record.fields.get(field).or_else(|| context.get(field));
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            parts.push(format!("{field}={}", redact_text(value)));
        }
    }
    if let Some(present) = record.progress_token_present {
        parts.push(format!("progress_token_present={}", python_bool(present)));
    }
    if parts.is_empty() {
        text
    } else {
        format!("{text} [{}]", parts.join(" "))
    }
}

fn target_name(target: &str) -> String {
    target.replace("::", ".")
}

fn target_matches(target: &str) -> bool {
    target == ROOT_TARGET
        || target
            .strip_prefix(ROOT_TARGET)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with("::"))
}

// Sinks

/// A file that rolls over at a size, like Python `RotatingFileHandler`, and stays private.
struct RotatingFile {
    path: PathBuf,
    max_bytes: u64,
    backup_count: u64,
    file: Option<File>,
    size: u64,
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn secure_parent(path: &Path) -> io::Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let existed = parent.exists();
    fs::create_dir_all(parent)?;
    // Never change the permissions of a directory that exists, such as /var/log. Harden only a new one.
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = existed;
    Ok(())
}

fn private_file_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

impl RotatingFile {
    fn open(path: &Path, max_bytes: u64, backup_count: u64) -> io::Result<Self> {
        secure_parent(path)?;
        let file = open_append(path)?;
        private_file_mode(path);
        let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Ok(Self {
            path: path.to_owned(),
            max_bytes,
            backup_count,
            file: Some(file),
            size,
        })
    }

    fn numbered(&self, index: u64) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(format!(".{index}"));
        PathBuf::from(name)
    }

    fn should_roll_over(&self, length: u64) -> bool {
        self.max_bytes > 0 && self.backup_count > 0 && self.size + length >= self.max_bytes
    }

    fn roll_over(&mut self) {
        self.file = None;
        for index in (1..self.backup_count).rev() {
            let (source, destination) = (self.numbered(index), self.numbered(index + 1));
            if source.exists() {
                if destination.exists() {
                    let _ = fs::remove_file(&destination);
                }
                let _ = fs::rename(&source, &destination);
            }
        }
        let first = self.numbered(1);
        if first.exists() {
            let _ = fs::remove_file(&first);
        }
        // Create the next private log before the file is opened again.
        if fs::rename(&self.path, &first).is_ok() {
            let _ = open_append(&self.path);
        }
        self.file = open_append(&self.path).ok();
        private_file_mode(&self.path);
        self.size = self
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |meta| meta.len());
    }

    fn write_line(&mut self, line: &str) {
        let bytes = line.as_bytes();
        if self.should_roll_over(bytes.len() as u64) {
            self.roll_over();
        }
        if let Some(file) = self.file.as_mut()
            && file.write_all(bytes).is_ok()
        {
            self.size += bytes.len() as u64;
        }
    }
}

enum Sink {
    File(RotatingFile),
    Stderr,
    #[cfg(test)]
    Writer(Box<dyn Write + Send>),
}

impl Sink {
    fn write_line(&mut self, line: &str) {
        match self {
            Sink::File(file) => file.write_line(line),
            Sink::Stderr => {
                let _ = io::stderr().write_all(line.as_bytes());
            }
            #[cfg(test)]
            Sink::Writer(writer) => {
                let _ = writer.write_all(line.as_bytes());
            }
        }
    }
}

/// One configured state of the logging: the settings, the level, and the sink.
struct Shared {
    settings: ResolvedLoggingConfig,
    threshold: u8,
    degraded: bool,
    sink: Mutex<Option<Sink>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> (i64, u32) {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (
        i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        elapsed.subsec_millis(),
    )
}

impl Shared {
    fn new(settings: ResolvedLoggingConfig, sink: Sink, degraded: bool) -> Self {
        let threshold = level_number(&settings.level).unwrap_or(30);
        Self {
            settings,
            threshold,
            degraded,
            sink: Mutex::new(Some(sink)),
        }
    }

    fn emit(&self, record: &Rec, context: &HashMap<&'static str, String>) {
        if record.level_no < self.threshold {
            return;
        }
        let (secs, millis) = now();
        let mut line = format_record(secs, millis, record, context);
        line.push('\n');
        if let Some(sink) = lock(&self.sink).as_mut() {
            sink.write_line(&line);
        }
    }

    fn close(&self) {
        lock(&self.sink).take();
    }
}

fn internal_record(level_no: u8, message: &str) -> Rec {
    Rec {
        level_no,
        name: ROOT_TARGET.to_owned(),
        message: message.to_owned(),
        ..Rec::default()
    }
}

type Slot = Arc<RwLock<Option<Arc<Shared>>>>;

/// The layer that writes the events of the `refract` targets. Build it through `Logger::subscriber`.
pub struct RefractLayer {
    slot: Slot,
}

impl RefractLayer {
    fn current(&self) -> Option<Arc<Shared>> {
        self.slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The values that a span binds to the correlation fields.
struct SpanFields(HashMap<&'static str, String>);

struct SpanVisitor<'a>(&'a mut HashMap<&'static str, String>);

impl SpanVisitor<'_> {
    fn keep(&mut self, field: &Field, value: String) {
        if let Some(name) = CONTEXT_FIELDS.iter().find(|name| **name == field.name()) {
            if value.is_empty() {
                self.0.remove(name);
            } else {
                self.0.insert(name, value);
            }
        }
    }
}

impl Visit for SpanVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.keep(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.keep(field, value.to_owned());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.keep(field, python_bool(value).to_owned());
    }
}

#[derive(Default)]
struct EventVisitor {
    message: Option<String>,
    exception: Option<String>,
    fields: HashMap<&'static str, String>,
    progress_token_present: Option<bool>,
    critical: bool,
}

impl EventVisitor {
    fn text(&mut self, field: &Field, value: String) {
        match field.name() {
            "message" => self.message = Some(value),
            "exception" => self.exception = Some(value),
            "progress_token_present" => self.progress_token_present = None,
            name => {
                if let Some(name) = CONTEXT_FIELDS.iter().find(|known| **known == name) {
                    self.fields.insert(name, value);
                }
            }
        }
    }
}

impl Visit for EventVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.text(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.text(field, value.to_owned());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        match field.name() {
            "progress_token_present" => self.progress_token_present = Some(value),
            "critical" => self.critical = value,
            _ => self.text(field, python_bool(value).to_owned()),
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.text(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.text(field, value.to_string());
    }
}

fn level_of(level: &Level) -> u8 {
    match *level {
        Level::ERROR => 40,
        Level::WARN => 30,
        Level::INFO => 20,
        Level::DEBUG => 10,
        Level::TRACE => 5,
    }
}

impl<S> Layer<S> for RefractLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        // The answer depends on the configuration, which changes while the process runs.
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        if !metadata.is_event() {
            return true;
        }
        match self.current() {
            Some(shared) => {
                let number = level_of(metadata.level());
                // An ERROR event can be CRITICAL, which only its fields tell.
                target_matches(metadata.target()) && (number >= shared.threshold || number == 40)
            }
            None => false,
        }
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = HashMap::new();
        attrs.record(&mut SpanVisitor(&mut fields));
        if fields.is_empty() {
            return;
        }
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SpanFields(fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut extensions = span.extensions_mut();
        if let Some(found) = extensions.get_mut::<SpanFields>() {
            values.record(&mut SpanVisitor(&mut found.0));
        } else {
            let mut fields = HashMap::new();
            values.record(&mut SpanVisitor(&mut fields));
            if !fields.is_empty() {
                extensions.insert(SpanFields(fields));
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let Some(shared) = self.current() else { return };
        if !target_matches(metadata.target()) {
            return;
        }
        let mut visitor = EventVisitor::default();
        event.record(&mut visitor);
        let mut level_no = level_of(metadata.level());
        if level_no == 40 && visitor.critical {
            level_no = 50;
        }
        if level_no < shared.threshold {
            return;
        }
        let mut context: HashMap<&'static str, String> = HashMap::new();
        if let Some(scope) = ctx.event_scope(event) {
            // From the innermost span outward, so that the innermost value wins.
            for span in scope {
                if let Some(found) = span.extensions().get::<SpanFields>() {
                    for (name, value) in &found.0 {
                        context.entry(name).or_insert_with(|| value.clone());
                    }
                }
            }
        }
        let record = Rec {
            level_no,
            name: target_name(metadata.target()),
            message: visitor.message.unwrap_or_default(),
            exception: visitor.exception,
            fields: visitor.fields,
            progress_token_present: visitor.progress_token_present,
        };
        shared.emit(&record, &context);
    }
}

/// The subscriber that `Logger::subscriber` builds.
pub type LogSubscriber = Layered<RefractLayer, Registry>;

/// One logging configuration with a replaceable sink. The process uses one, behind `init_logging`. A test
/// or an embedding program can own others and use `subscriber` with `tracing::subscriber::with_default`.
#[derive(Clone, Default)]
pub struct Logger {
    slot: Slot,
}

struct Configured {
    shared: Arc<Shared>,
    fresh: bool,
}

impl Logger {
    pub fn new() -> Self {
        Self::default()
    }

    /// A subscriber that writes through this logger.
    pub fn subscriber(&self) -> LogSubscriber {
        Registry::default().with(RefractLayer {
            slot: Arc::clone(&self.slot),
        })
    }

    /// Configure the rotating log file. A call with the same settings does nothing. A call with other settings,
    /// or after a file sink failed, replaces the sink. Without a usable file, the log goes to stderr.
    pub fn configure(
        &self,
        options: Option<&LoggingConfig>,
        overrides: Option<&HashMap<String, String>>,
    ) -> Result<ResolvedLoggingConfig, LoggingError> {
        self.configure_with(options, overrides, &process_env)
            .map(|configured| configured.shared.settings.clone())
    }

    fn configure_with(
        &self,
        options: Option<&LoggingConfig>,
        overrides: Option<&HashMap<String, String>>,
        env: Env<'_>,
    ) -> Result<Configured, LoggingError> {
        let settings = resolve_config_with(options, overrides, env)?;
        let mut slot = self.slot.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(current) = slot.as_ref()
            && current.settings == settings
            && !current.degraded
        {
            return Ok(Configured {
                shared: Arc::clone(current),
                fresh: false,
            });
        }
        if let Some(previous) = slot.take() {
            previous.close();
        }
        let mut file_error: Option<io::Error> = None;
        let mut sink = None;
        if let Some(path) = &settings.file {
            match RotatingFile::open(path, settings.max_bytes, settings.backup_count) {
                Ok(file) => sink = Some(Sink::File(file)),
                Err(error) => file_error = Some(error),
            }
        }
        let degraded = file_error.is_some();
        let shared = Arc::new(Shared::new(
            settings,
            sink.unwrap_or(Sink::Stderr),
            degraded,
        ));
        let no_context = HashMap::new();
        shared.emit(
            &internal_record(20, "Application logging configured"),
            &no_context,
        );
        if file_error.is_some() {
            shared.emit(
                &internal_record(30, "File logging unavailable; using stderr"),
                &no_context,
            );
        }
        *slot = Some(Arc::clone(&shared));
        Ok(Configured {
            shared,
            fresh: true,
        })
    }

    /// Flush and close the sink. Events after this call are dropped.
    pub fn shutdown(&self) {
        let mut slot = self.slot.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = slot.take() {
            previous.close();
        }
    }

    /// True when the last configuration wanted a file and fell back to stderr.
    pub fn is_degraded(&self) -> bool {
        self.slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|shared| shared.degraded)
    }

    /// The settings of the current configuration.
    pub fn settings(&self) -> Option<ResolvedLoggingConfig> {
        self.slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|shared| shared.settings.clone())
    }

    #[cfg(test)]
    fn install_writer(&self, level: &str, writer: Box<dyn Write + Send>) {
        let settings = resolved_logging_config(level, None, 1, 0).unwrap();
        let shared = Arc::new(Shared::new(settings, Sink::Writer(writer), false));
        *self.slot.write().unwrap_or_else(PoisonError::into_inner) = Some(shared);
    }
}

/// The owner of the logging of the process. Dropping it flushes and closes the log file.
#[must_use = "dropping the guard closes the log file"]
pub struct LogGuard {
    logger: Logger,
    shared: Option<Arc<Shared>>,
}

impl LogGuard {
    /// The settings that the process logs with.
    pub fn settings(&self) -> ResolvedLoggingConfig {
        self.shared
            .as_ref()
            .map(|shared| shared.settings.clone())
            .or_else(|| self.logger.settings())
            .unwrap()
    }

    /// True when the log file could not open and the log goes to stderr.
    pub fn is_degraded(&self) -> bool {
        self.logger.is_degraded()
    }
}

impl fmt::Debug for LogGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogGuard")
            .field("settings", &self.logger.settings())
            .finish()
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        let Some(shared) = self.shared.take() else {
            return;
        };
        let mut slot = self
            .logger
            .slot
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &shared))
        {
            slot.take();
        }
        shared.close();
    }
}

static GLOBAL: Mutex<Option<Logger>> = Mutex::new(None);

/// Configure the logging of the process: install the global `tracing` subscriber on the first call and
/// set the rotating log file. `log_file` and `log_level` are the CLI overrides. The environment variables
/// `REFRACT_LOG_LEVEL`, `REFRACT_LOG_FILE`, `REFRACT_LOG_MAX_BYTES`, and `REFRACT_LOG_BACKUP_COUNT` come
/// before `config`, and `log_file` comes before the environment.
pub fn init_logging(
    config: &LoggingConfig,
    log_file: Option<&Path>,
    log_level: Option<&str>,
) -> Result<LogGuard, LoggingError> {
    let mut overrides = HashMap::new();
    if let Some(level) = log_level {
        overrides.insert("REFRACT_LOG_LEVEL".to_owned(), level.to_owned());
    }
    if let Some(path) = log_file {
        overrides.insert(
            "REFRACT_LOG_FILE".to_owned(),
            path.to_string_lossy().into_owned(),
        );
    }
    let mut global = lock(&GLOBAL);
    let logger = match global.as_ref() {
        Some(found) => found.clone(),
        None => {
            let created = Logger::new();
            tracing::subscriber::set_global_default(created.subscriber())
                .map_err(|_| LoggingError::SubscriberAlreadySet)?;
            *global = Some(created.clone());
            created
        }
    };
    let configured = logger.configure_with(Some(config), Some(&overrides), &process_env)?;
    Ok(LogGuard {
        logger,
        shared: configured.fresh.then_some(configured.shared),
    })
}

/// Bind correlation fields to the events inside the returned span. Use `.entered()` or `Instrument`. Only
/// the names in `CONTEXT_FIELDS` bind, and an empty value does not.
pub fn log_context(values: &[(&str, &str)]) -> tracing::Span {
    use tracing::field::Empty;

    let span = tracing::info_span!(
        target: "refract.log_context",
        "log_context",
        request_id = Empty,
        project_id = Empty,
        job_id = Empty,
        stage_id = Empty,
        target_id = Empty,
    );
    for (name, value) in values {
        if !value.is_empty() && CONTEXT_FIELDS.contains(name) {
            span.record(*name, *value);
        }
    }
    span
}

/// Translations of the cases of `server/tests/test_logging.py`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config_at;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl Write for Buf {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            lock(&self.0).extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Buf {
        fn text(&self) -> String {
            String::from_utf8(lock(&self.0).clone()).unwrap()
        }
    }

    fn memory(level: &str) -> (Logger, Buf) {
        let logger = Logger::new();
        let buf = Buf::default();
        logger.install_writer(level, Box::new(buf.clone()));
        (logger, buf)
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn file_options(path: &Path) -> LoggingConfig {
        LoggingConfig {
            file: Some(path.to_owned()),
            ..LoggingConfig::default()
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn read_all(dir: &Path, prefix: &str) -> String {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(prefix))
            .collect();
        names.sort();
        names
            .iter()
            .map(|name| fs::read_to_string(dir.join(name)).unwrap())
            .collect()
    }

    fn log_strict(logging: &str) -> String {
        format!(
            "schema_version = 4\n\n[daemon]\ndefault_profile = \"balanced\"\n\n[[targets]]\nid = \"primary\"\nbackend = \"codex\"\n\n[profiles.balanced]\nworker = \"primary\"\nreview = \"primary\"\nadvise = \"primary\"\n\n[logging]\n{logging}\n"
        )
    }

    #[test]
    fn logging_config_loads_relative_to_refract_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("state");
        fs::create_dir_all(&home).unwrap();
        let path = home.join("config.toml");
        fs::write(&path, log_strict("\nlevel = \"debug\"\nfile = \"logs/service.log\"\nmax_bytes = 4096\nbackup_count = 7\n")).unwrap();
        let settings = load_config_at(&path, &home).unwrap().logging;
        assert_eq!(settings.level, "DEBUG");
        assert_eq!(settings.file, Some(home.join("logs").join("service.log")));
        assert_eq!((settings.max_bytes, settings.backup_count), (4096, 7));
    }

    #[test]
    fn invalid_logging_configuration_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, log_strict("level = 'loud'")).unwrap();
        let error = load_config_at(&path, dir.path()).unwrap_err();
        assert!(error.message().contains("level"), "{}", error.message());
    }

    #[test]
    fn logging_environment_overrides_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_of(&[
            ("REFRACT_LOG_LEVEL", "ERROR"),
            ("REFRACT_LOG_FILE", "off"),
            ("REFRACT_LOG_MAX_BYTES", "1234"),
            ("REFRACT_LOG_BACKUP_COUNT", "2"),
        ]);
        let settings = resolve_config_with(
            Some(&file_options(&dir.path().join("ignored.log"))),
            None,
            &env,
        )
        .unwrap();
        assert_eq!(
            settings,
            ResolvedLoggingConfig {
                level: "ERROR".to_owned(),
                file: None,
                max_bytes: 1234,
                backup_count: 2
            }
        );
    }

    #[test]
    fn overrides_come_before_the_environment() {
        let env = env_of(&[
            ("REFRACT_LOG_LEVEL", "ERROR"),
            ("REFRACT_LOG_MAX_BYTES", "99"),
        ]);
        let overrides: HashMap<String, String> = [
            ("REFRACT_LOG_LEVEL".to_owned(), "debug".to_owned()),
            ("REFRACT_LOG_MAX_BYTES".to_owned(), String::new()),
        ]
        .into();
        let settings =
            resolve_config_with(Some(&LoggingConfig::default()), Some(&overrides), &env).unwrap();
        // An override that is present but empty hides the environment value, like Python `option()`.
        assert_eq!(
            (settings.level.as_str(), settings.max_bytes),
            ("DEBUG", 10_485_760)
        );
    }

    #[test]
    fn relative_environment_log_file_uses_refract_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("state");
        let env = env_of(&[
            ("REFRACT_HOME", home.to_str().unwrap()),
            ("REFRACT_LOG_FILE", "logs/application.log"),
        ]);
        let options = file_options(&dir.path().join("configured.log"));
        let settings = resolve_config_with(Some(&options), None, &env).unwrap();
        assert_eq!(
            settings.file,
            Some(home.join("logs").join("application.log"))
        );
    }

    #[test]
    fn defaults_without_options_use_the_refract_home() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_of(&[("REFRACT_HOME", dir.path().to_str().unwrap())]);
        let settings = resolve_config_with(None, None, &env).unwrap();
        assert_eq!(settings.file, Some(dir.path().join("refract.log")));
        assert_eq!(
            (
                settings.level.as_str(),
                settings.max_bytes,
                settings.backup_count
            ),
            ("INFO", 10_485_760, 5)
        );
    }

    #[test]
    fn invalid_environment_values_are_rejected_with_the_python_messages() {
        let options = LoggingConfig::default();
        let cases = [
            ("REFRACT_LOG_LEVEL", "loud", "Invalid logging level: 'loud'"),
            (
                "REFRACT_LOG_MAX_BYTES",
                "abc",
                "REFRACT_LOG_MAX_BYTES must be an integer",
            ),
            (
                "REFRACT_LOG_MAX_BYTES",
                "0",
                "REFRACT_LOG_MAX_BYTES must be at least 1",
            ),
            (
                "REFRACT_LOG_BACKUP_COUNT",
                "-1",
                "REFRACT_LOG_BACKUP_COUNT must be at least 0",
            ),
            (
                "REFRACT_LOG_BACKUP_COUNT",
                "1.5",
                "REFRACT_LOG_BACKUP_COUNT must be an integer",
            ),
        ];
        for (name, value, message) in cases {
            let error =
                resolve_config_with(Some(&options), None, &env_of(&[(name, value)])).unwrap_err();
            assert_eq!(error.to_string(), message, "{name}={value}");
        }
        let accepted = env_of(&[
            ("REFRACT_LOG_MAX_BYTES", " +1_000 "),
            ("REFRACT_LOG_LEVEL", " warn "),
        ]);
        let settings = resolve_config_with(Some(&options), None, &accepted).unwrap();
        assert_eq!(
            (settings.max_bytes, settings.level.as_str()),
            (1000, "WARN")
        );
    }

    #[test]
    fn python_int_parsing_rules() {
        for (text, expected) in [
            ("12", Some(12)),
            (" -3 ", Some(-3)),
            ("1_0", Some(10)),
            ("+7", Some(7)),
            ("", None),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("0x10", None),
            ("1e3", None),
            ("-", None),
        ] {
            assert_eq!(py_int(text), expected, "{text:?}");
        }
    }

    #[test]
    fn text_logging_has_context_and_redaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("application.log");
        let logger = Logger::new();
        logger
            .configure_with(Some(&file_options(&path)), None, &no_env)
            .unwrap();
        tracing::subscriber::with_default(logger.subscriber(), || {
            let _context = log_context(&[
                ("project_id", "project-1"),
                ("job_id", "job-1"),
                ("stage_id", "review"),
            ])
            .entered();
            tracing::warn!(
                target: "refract.test",
                target_id = "target-1",
                event = "test.failed",
                "request failed authorization=Bearer secret-token-value"
            );
        });
        logger.shutdown();
        let text = fs::read_to_string(&path).unwrap();
        let line = text
            .lines()
            .find(|item| item.contains("request failed"))
            .unwrap();
        assert!(line.contains("Z WARNING refract.test: "), "{line}");
        for expected in [
            "project_id=project-1",
            "job_id=job-1",
            "stage_id=review",
            "target_id=target-1",
        ] {
            assert!(line.contains(expected), "{line}");
        }
        assert!(!line.contains("secret-token-value"), "{line}");
        assert!(line.contains("authorization=[REDACTED]"), "{line}");
        let stamp = Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z ").unwrap();
        assert!(stamp.is_match(line), "{line}");
        assert!(
            text.contains("INFO refract: Application logging configured"),
            "{text}"
        );
    }

    #[test]
    fn format_record_matches_the_python_text_format() {
        let mut record = Rec {
            level_no: 40,
            name: "refract.test".to_owned(),
            message: "failed token=abc123".to_owned(),
            ..Rec::default()
        };
        record.fields.insert("target_id", "t-1".to_owned());
        record.progress_token_present = Some(true);
        let context: HashMap<&'static str, String> = [
            ("job_id", "job-1".to_owned()),
            ("target_id", "ignored".to_owned()),
        ]
        .into();
        assert_eq!(
            format_record(1_700_000_000, 7, &record, &context),
            "2023-11-14T22:13:20.007Z ERROR refract.test: failed token=[REDACTED] [job_id=job-1 target_id=t-1 progress_token_present=True]"
        );
        record.fields.insert("target_id", String::new());
        record.progress_token_present = None;
        record.exception = Some("Error: password=hunter2\n".to_owned());
        assert_eq!(
            format_record(0, 0, &record, &HashMap::new()),
            "1970-01-01T00:00:00.000Z ERROR refract.test: failed token=[REDACTED]\nError: password=[REDACTED]\n"
        );
    }

    #[test]
    fn nested_log_contexts_merge_and_restore() {
        let (logger, buf) = memory("INFO");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::info!(target: "refract.test", "outside before");
            let _outer = log_context(&[("project_id", "project-1")]).entered();
            tracing::info!(target: "refract.test", "outer");
            {
                let _inner = log_context(&[
                    ("job_id", "job-1"),
                    ("project_id", "project-2"),
                    ("unknown", "x"),
                    ("stage_id", ""),
                ])
                .entered();
                tracing::info!(target: "refract.test", "inner");
            }
            tracing::info!(target: "refract.test", "outer again");
        });
        drop(logger);
        let lines: Vec<String> = buf.text().lines().map(str::to_owned).collect();
        let suffix = |line: &str| line.split_once("refract.test: ").unwrap().1.to_owned();
        assert_eq!(
            lines.iter().map(|line| suffix(line)).collect::<Vec<_>>(),
            [
                "outside before",
                "outer [project_id=project-1]",
                "inner [project_id=project-2 job_id=job-1]",
                "outer again [project_id=project-1]",
            ]
        );
    }

    #[test]
    fn log_context_does_not_cross_threads() {
        let (logger, buf) = memory("INFO");
        let subscriber = logger.subscriber();
        tracing::subscriber::with_default(subscriber, || {
            let _context = log_context(&[("project_id", "project-1")]).entered();
            std::thread::spawn(|| tracing::info!(target: "refract.test", "other thread"))
                .join()
                .unwrap();
        });
        assert_eq!(
            buf.text(),
            "",
            "a thread without the subscriber writes nothing"
        );
    }

    #[test]
    fn configure_retries_a_degraded_file_sink() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file where the parent directory of the log should be makes the first attempt fail.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "x").unwrap();
        let path = blocker.join("recovered.log");
        let options = file_options(&path);
        let logger = Logger::new();
        logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        assert!(logger.is_degraded());

        fs::remove_file(&blocker).unwrap();
        logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        assert!(!logger.is_degraded());
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::info!(target: "refract.recovery", "file sink recovered");
        });
        logger.shutdown();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("file sink recovered")
        );
    }

    #[test]
    fn configure_is_idempotent_and_rotates_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("application.log");
        let options = LoggingConfig {
            level: "INFO".to_owned(),
            file: Some(path.clone()),
            max_bytes: 300,
            backup_count: 2,
        };
        let logger = Logger::new();
        let first = logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        let second = logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        assert!(first.fresh && !second.fresh);
        assert!(Arc::ptr_eq(&first.shared, &second.shared));
        tracing::subscriber::with_default(logger.subscriber(), || {
            for index in 0..30 {
                tracing::info!(target: "refract.rotation", "rotation record {} {}", index, "x".repeat(40));
            }
        });
        logger.shutdown();
        assert!(path.exists());
        assert!(dir.path().join("application.log.1").exists());
        assert!(dir.path().join("application.log.2").exists());
        assert!(!dir.path().join("application.log.3").exists());
        assert!(read_all(dir.path(), "application.log").contains("rotation record"));
        assert!(read_all(dir.path(), "application.log").contains("rotation record 29 "));
    }

    #[test]
    fn a_zero_backup_count_never_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("application.log");
        let options = LoggingConfig {
            file: Some(path.clone()),
            max_bytes: 100,
            backup_count: 0,
            ..LoggingConfig::default()
        };
        let logger = Logger::new();
        logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        tracing::subscriber::with_default(logger.subscriber(), || {
            for index in 0..10 {
                tracing::info!(target: "refract.rotation", "record {} {}", index, "x".repeat(40));
            }
        });
        logger.shutdown();
        assert!(!dir.path().join("application.log.1").exists());
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 11);
    }

    #[cfg(unix)]
    #[test]
    fn log_files_stay_private_across_rotation_without_changing_parent() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("application.log");
        let options = LoggingConfig {
            file: Some(path),
            max_bytes: 300,
            backup_count: 2,
            ..LoggingConfig::default()
        };
        let logger = Logger::new();
        logger
            .configure_with(Some(&options), None, &no_env)
            .unwrap();
        tracing::subscriber::with_default(logger.subscriber(), || {
            for index in 0..30 {
                tracing::info!(target: "refract.privacy", "private record {} {}", index, "x".repeat(40));
            }
        });
        logger.shutdown();
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 3);
        for file in &files {
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600,
                "{file:?}"
            );
        }
        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_new_log_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("application.log");
        let logger = Logger::new();
        logger
            .configure_with(Some(&file_options(&path)), None, &no_env)
            .unwrap();
        logger.shutdown();
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[derive(Debug)]
    struct Failure;

    #[test]
    fn exceptions_are_reported_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exceptions.log");
        let logger = Logger::new();
        logger
            .configure_with(Some(&file_options(&path)), None, &no_env)
            .unwrap();
        tracing::subscriber::with_default(logger.subscriber(), || {
            let _ = Failure;
            let error = "ValueError: token=exception-secret";
            tracing::error!(target: "refract.exceptions", exception = %error, "Failed password=message-secret");
        });
        logger.shutdown();
        let output = fs::read_to_string(&path).unwrap();
        assert!(output.contains("ValueError"), "{output}");
        assert!(!output.contains("exception-secret"), "{output}");
        assert!(!output.contains("message-secret"), "{output}");
        assert!(
            output.contains(
                "ERROR refract.exceptions: Failed password=[REDACTED]\nValueError: token=[REDACTED]"
            ),
            "{output}"
        );
    }

    #[test]
    fn logging_does_not_create_a_crash_log() {
        let dir = tempfile::tempdir().unwrap();
        let logger = Logger::new();
        logger
            .configure_with(
                Some(&file_options(&dir.path().join("application.log"))),
                None,
                &no_env,
            )
            .unwrap();
        logger.shutdown();
        assert!(!dir.path().join("application.crash.log").exists());
    }

    #[test]
    fn progress_token_presence_boolean_is_visible_in_text_output() {
        for present in [true, false] {
            let (logger, buf) = memory("INFO");
            tracing::subscriber::with_default(logger.subscriber(), || {
                tracing::info!(target: "refract.mcp", operation = "wait", progress_token_present = present, "MCP tool request started");
            });
            let expected = format!(
                "progress_token_present={}",
                if present { "True" } else { "False" }
            );
            assert!(buf.text().contains(&expected), "{}", buf.text());
        }
    }

    #[test]
    fn progress_token_presence_rejects_non_boolean_and_redacts_secrets() {
        let (logger, buf) = memory("INFO");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::info!(
                target: "refract.mcp",
                operation = "wait",
                progress_token_present = "raw-progress-token-value",
                progress_token = "another-secret-token-value",
                api_key = "api-secret-value",
                "request token=message-secret-value"
            );
        });
        let output = buf.text();
        assert!(!output.contains("progress_token_present"), "{output}");
        for secret in [
            "message-secret-value",
            "raw-progress-token-value",
            "another-secret-token-value",
            "api-secret-value",
        ] {
            assert!(!output.contains(secret), "{output}");
        }
    }

    #[test]
    fn redact_text_sanitizes_bearer_tokens_and_api_keys() {
        let raw = "Expected Bearer my-secret-token and sk-1234567890abcdef and password: topsecret";
        let sanitized = redact_text(raw);
        assert_eq!(
            sanitized,
            "Expected [REDACTED] and [REDACTED] and password: [REDACTED]"
        );
        assert_eq!(
            redact_text("api-key = abc, x token:def;"),
            "api-key = [REDACTED], x token:[REDACTED];"
        );
        assert_eq!(redact_text("nothing to hide"), "nothing to hide");
    }

    #[test]
    fn sensitive_keys_hide_their_values() {
        for key in [
            "Authorization",
            "cookie",
            "PASSWORD",
            "passwd",
            "client_secret",
            "progress_token",
            "api_key",
            "api-key",
            "apikey",
            "credentials",
        ] {
            assert!(is_sensitive_key(key), "{key}");
        }
        for key in ["", "operation", "target_id"] {
            assert!(!is_sensitive_key(key), "{key:?}");
        }
        let value = serde_json::json!({"a": "token=x", "api_key": "plain", "n": 5, "list": ["Bearer abc", true], "none": null});
        assert_eq!(
            safe_value(&value, ""),
            serde_json::json!({"a": "token=[REDACTED]", "api_key": "[REDACTED]", "n": 5, "list": ["[REDACTED]", true], "none": null})
        );
        assert_eq!(
            safe_value(&serde_json::json!("x"), "secret"),
            serde_json::json!("[REDACTED]")
        );
    }

    #[test]
    fn log_file_disable_helper_accepts_every_sentinel() {
        for value in [
            "false", "FALSE", "", "  ", "none", "None", "off", "OFF", "-",
        ] {
            assert!(is_log_file_disabled(value), "{value:?}");
        }
    }

    #[test]
    fn log_file_disable_helper_rejects_paths() {
        for value in ["refract.log", "/tmp/x.log", "no", "offline"] {
            assert!(!is_log_file_disabled(value), "{value:?}");
        }
    }

    #[test]
    fn cli_override_and_config_share_the_disable_helper() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_of(&[("REFRACT_HOME", dir.path().to_str().unwrap())]);
        for value in ["false", "off", "-", "None", ""] {
            assert_eq!(log_file_override(&env, value), None, "{value:?}");
        }
        assert_eq!(
            log_file_override(&env, "a/b.log"),
            Some(dir.path().join("a").join("b.log"))
        );
        let absolute = dir.path().join("abs.log");
        assert_eq!(
            log_file_override(&env, absolute.to_str().unwrap()),
            Some(absolute)
        );
    }

    #[test]
    fn level_filter_target_filter_and_critical_records() {
        let (logger, buf) = memory("WARNING");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::info!(target: "refract.test", "info hidden");
            tracing::warn!(target: "refract::config::load", "warn shown");
            tracing::error!(target: "refract", critical = true, "critical shown");
            tracing::warn!(target: "other_crate", "foreign hidden");
            tracing::warn!(target: "refract_agent_cli::driver", "library hidden");
        });
        let lines: Vec<String> = buf.text().lines().map(str::to_owned).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains("WARNING refract.config.load: warn shown"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("CRITICAL refract: critical shown"),
            "{}",
            lines[1]
        );

        let (logger, buf) = memory("CRITICAL");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::error!(target: "refract", "plain error hidden");
            tracing::error!(target: "refract", critical = true, "critical shown");
        });
        assert_eq!(buf.text().lines().count(), 1, "{}", buf.text());

        let (logger, buf) = memory("DEBUG");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::debug!(target: "refract.test", "debug shown");
            tracing::trace!(target: "refract.test", "trace hidden");
        });
        assert_eq!(buf.text().lines().count(), 1, "{}", buf.text());
    }

    #[test]
    fn events_after_shutdown_are_dropped() {
        let (logger, buf) = memory("INFO");
        tracing::subscriber::with_default(logger.subscriber(), || {
            tracing::info!(target: "refract.test", "before");
            logger.shutdown();
            tracing::info!(target: "refract.test", "after");
        });
        assert_eq!(buf.text().lines().count(), 1);
    }

    #[test]
    fn a_failed_file_sink_falls_back_to_stderr_with_a_warning_text() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "x").unwrap();
        let logger = Logger::new();
        let configured = logger
            .configure_with(Some(&file_options(&blocker.join("a.log"))), None, &no_env)
            .unwrap();
        assert!(configured.shared.degraded);
        assert!(matches!(
            lock(&configured.shared.sink).as_ref(),
            Some(Sink::Stderr)
        ));
    }

    // init_logging installs the global subscriber, so this test binary calls it once only.
    #[test]
    fn init_logging_installs_the_global_subscriber_and_the_guard_closes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = LoggingConfig {
            level: "DEBUG".to_owned(),
            ..LoggingConfig::default()
        };
        let override_path = dir.path().join("cli.log");
        let guard = init_logging(&config, Some(&override_path), None).unwrap();
        assert_eq!(guard.settings().file, Some(override_path.clone()));
        assert!(!guard.is_degraded());
        let again = init_logging(&config, Some(&override_path), None).unwrap();
        tracing::info!(target: "refract.global", "from the global subscriber");
        drop(again);
        tracing::info!(target: "refract.global", "still open after the second guard");
        drop(guard);
        tracing::info!(target: "refract.global", "closed");
        let text = fs::read_to_string(&override_path).unwrap();
        assert!(text.contains("from the global subscriber"), "{text}");
        assert!(text.contains("still open after the second guard"), "{text}");
        assert!(!text.contains("closed"), "{text}");
    }

    #[test]
    fn debug_output_of_the_config_types_has_no_secrets() {
        let env = env_of(&[("REFRACT_LOG_LEVEL", "info")]);
        let settings = resolve_config_with(Some(&LoggingConfig::default()), None, &env).unwrap();
        assert!(format!("{settings:?}").contains("INFO"));
        let guard_text = format!("{:?}", Logger::new().settings());
        assert_eq!(guard_text, "None");
    }
}
