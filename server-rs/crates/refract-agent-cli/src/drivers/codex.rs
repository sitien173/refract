//! Port of `coding_agent_cli/_drivers/codex.py`: the Codex CLI driver and its JSONL stream parser.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::common::{
    as_array, as_int, as_object, as_str, cloned_or_null, non_empty_str, plain_int,
};
use crate::args::{py_repr, reject_conflicts, reject_transport_flags, reject_unsupported};
use crate::classify::keyword_code;
use crate::driver::{CliDriver, Facts, Launch, ParseResult, Parser, ReadBack, RequestError};
use crate::events::{Activity, Event, Evidence, FileChange, Stream, ToolStatus};
use crate::types::{Diagnostic, ErrorCode, Request, Usage, py_strip};

const OWNED_FLAGS: [&str; 1] = ["--json"];
const SUPPORTED_OPTIONS: [&str; 2] = ["model", "reasoning"];
const MODEL_FLAGS: [(&str, &[&str]); 1] = [("model", &["--model", "-m"])];
const ROLLOUT_MAX_ENTRIES: usize = 10_000;
const ROLLOUT_FULL_READ_BYTES: u64 = 2 * 1024 * 1024;
const ROLLOUT_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const ROLLOUT_FIRST_LINE_BYTES: u64 = 64 * 1024;

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
        .expect("valid regex")
});

/// Return `value` as a TOML basic string with control characters escaped.
fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ch if (ch as u32) < 0x20 || ch as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", ch as u32))
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Return the first raw arg setting the working directory, or `None`.
fn cd_flag(args: &[String]) -> Option<&str> {
    args.iter().map(String::as_str).find(|token| {
        *token == "--cd"
            || token.starts_with("--cd=")
            || (token.starts_with("-C") && !token.starts_with("--"))
    })
}

fn is_reasoning_override(assignment: &str) -> bool {
    assignment
        .split_once('=')
        .is_some_and(|(key, _)| py_strip(key) == "model_reasoning_effort")
}

/// Return true when `args` sets `model_reasoning_effort=...` through `-c` or `--config`.
fn has_reasoning_conflict(args: &[String]) -> bool {
    args.iter().enumerate().any(|(index, token)| {
        if token == "-c" || token == "--config" {
            args.get(index + 1)
                .is_some_and(|next| is_reasoning_override(next))
        } else if token.starts_with("-c=") || token.starts_with("--config=") {
            token
                .split_once('=')
                .is_some_and(|(_, rhs)| is_reasoning_override(rhs))
        } else if let Some(rest) = token.strip_prefix("-c") {
            is_reasoning_override(rest)
        } else {
            false
        }
    })
}

fn entity_id(item: &Map<String, Value>) -> Option<String> {
    non_empty_str(item.get("id")).map(str::to_string)
}

fn classify_error_message(message: &str) -> Diagnostic {
    let code = keyword_code(message).unwrap_or_else(|| {
        let lowered = message.to_lowercase();
        // The CLI says "The '...' model is not supported..." for an unknown model.
        if lowered.contains("model") && lowered.contains("not supported") {
            ErrorCode::InvalidModel
        } else {
            ErrorCode::ExecutionError
        }
    });
    Diagnostic::new(code, message)
}

fn error_precedence(error: &Diagnostic) -> u8 {
    match error.code {
        ErrorCode::Auth => 5,
        ErrorCode::InvalidModel | ErrorCode::ContextOverflow => 4,
        ErrorCode::ServiceError => 3,
        _ => 1,
    }
}

fn tool_status(item: &Map<String, Value>, exit_code: Option<i64>) -> ToolStatus {
    if let Some(code) = exit_code {
        return if code == 0 {
            ToolStatus::Completed
        } else {
            ToolStatus::Error
        };
    }
    if as_str(item.get("type")) == Some("command_execution") {
        return ToolStatus::Unknown;
    }
    match as_str(item.get("status")) {
        Some("completed") => ToolStatus::Completed,
        Some("failed") => ToolStatus::Error,
        _ => ToolStatus::Unknown,
    }
}

fn file_changes(item: &Map<String, Value>, entity_id: &Option<String>) -> Vec<Event> {
    let Some(changes) = as_array(item.get("changes")) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for entry in changes.iter().filter_map(Value::as_object) {
        let Some(path) = non_empty_str(entry.get("path")) else {
            continue;
        };
        let change = match as_str(entry.get("kind")) {
            Some("add") => FileChange::Added,
            Some("update") => FileChange::Modified,
            Some("delete") => FileChange::Deleted,
            _ => FileChange::Unknown,
        };
        events.push(Event::file_changed(
            path,
            change,
            Evidence::Reported,
            entity_id.clone(),
        ));
    }
    events
}

fn home_dir() -> Option<PathBuf> {
    let variables: &[&str] = if cfg!(windows) {
        &["USERPROFILE", "HOME"]
    } else {
        &["HOME"]
    };
    variables
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn codex_home(req: &Request) -> Option<PathBuf> {
    let configured = req
        .env
        .get("CODEX_HOME")
        .cloned()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("CODEX_HOME")
                .ok()
                .filter(|value| !value.is_empty())
        });
    match configured {
        None => Some(home_dir()?.join(".codex")),
        Some(configured) => {
            let home = PathBuf::from(configured);
            Some(if home.is_absolute() {
                home
            } else {
                req.cwd.join(home)
            })
        }
    }
}

/// The entry budget of one rollout search. Python raises `OSError` when it runs out.
struct Budget(usize);

impl Budget {
    fn check(&self) -> std::io::Result<()> {
        if self.0 == 0 {
            return Err(std::io::Error::other("rollout search limit reached"));
        }
        Ok(())
    }
}

/// Take the next entry of `entries`. The budget is checked before each take, so the walk never takes
/// more than the budget, and it fails when the budget is gone before the end is seen.
fn next_budgeted(
    entries: &mut fs::ReadDir,
    budget: &mut Budget,
) -> std::io::Result<Option<fs::DirEntry>> {
    budget.check()?;
    match entries.next() {
        None => Ok(None),
        Some(entry) => {
            budget.0 -= 1;
            Ok(Some(entry?))
        }
    }
}

/// Order digit strings by their numeric value, largest first, without a size limit.
fn numeric_key(name: &str) -> (usize, String) {
    let trimmed = name.trim_start_matches('0');
    (trimmed.len(), trimmed.to_string())
}

/// Return the numeric-named sub-folders of `folder`, newest first. Symlinks are skipped.
fn numeric_folders(folder: &Path, budget: &mut Budget) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut entries = fs::read_dir(folder)?;
    let mut found = Vec::new();
    while let Some(entry) = next_budgeted(&mut entries, budget)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.is_empty()
            && name.bytes().all(|byte| byte.is_ascii_digit())
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            found.push((name, entry.path()));
        }
    }
    found.sort_by_key(|left| std::cmp::Reverse(numeric_key(&left.0)));
    Ok(found)
}

/// Return the newest rollout file of `session_id` under `sessions`, or `None`.
fn find_rollout(sessions: &Path, session_id: &str) -> std::io::Result<Option<PathBuf>> {
    let mut budget = Budget(ROLLOUT_MAX_ENTRIES);
    let suffix = format!("-{session_id}.jsonl");
    for (_, year) in numeric_folders(sessions, &mut budget)? {
        for (_, month) in numeric_folders(&year, &mut budget)? {
            for (_, day) in numeric_folders(&month, &mut budget)? {
                let mut names: Vec<String> = Vec::new();
                let mut entries = fs::read_dir(&day)?;
                let walked: std::io::Result<()> = (|| {
                    while let Some(entry) = next_budgeted(&mut entries, &mut budget)? {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with("rollout-")
                            && name.ends_with(&suffix)
                            && entry.file_type().is_ok_and(|kind| kind.is_file())
                        {
                            names.push(name);
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = walked
                    && names.is_empty()
                {
                    return Err(error);
                }
                if let Some(newest) = names.iter().max() {
                    return Ok(Some(day.join(newest)));
                }
            }
        }
    }
    Ok(None)
}

fn read_up_to(file: &mut File, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    file.by_ref().take(limit).read_to_end(&mut data)?;
    Ok(data)
}

fn open_rollout(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    options.open(path)
}

/// Return the whole file, or its first line plus its last 2 MiB.
///
/// Return `None` when the path is not a regular file, or when a large file has no newline in its first
/// 64 KiB.
fn read_rollout(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Ok(None);
    }
    let mut file = open_rollout(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let size = metadata.len();
    if size <= ROLLOUT_FULL_READ_BYTES {
        return Ok(Some(read_up_to(&mut file, ROLLOUT_FULL_READ_BYTES)?));
    }
    let head = read_up_to(&mut file, ROLLOUT_FIRST_LINE_BYTES)?;
    let Some(newline) = head.iter().position(|byte| *byte == b'\n') else {
        return Ok(None);
    };
    let first = &head[..newline];
    file.seek(SeekFrom::Start(size - ROLLOUT_TAIL_BYTES - 1))?;
    let window = read_up_to(&mut file, ROLLOUT_TAIL_BYTES + 1)?;
    let (before, tail) = window.split_at(window.len().min(1));
    let tail = if before == b"\n" {
        tail
    } else {
        // The window starts inside a line. Drop that partial line.
        match tail.iter().position(|byte| *byte == b'\n') {
            Some(index) => &tail[index + 1..],
            None => &[],
        }
    };
    let mut data = first.to_vec();
    data.push(b'\n');
    data.extend_from_slice(tail);
    Ok(Some(data))
}

fn json_object(line: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// Return `(context_used, context_window)` from the last usable `token_count` line, or `None`.
fn context_from_rollout(data: &[u8], session_id: &str) -> Option<(i64, Option<i64>)> {
    let text = String::from_utf8_lossy(data);
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines.pop();
    let meta = json_object(lines.first()?)?;
    let payload = as_object(meta.get("payload"))?;
    if as_str(meta.get("type")) != Some("session_meta") {
        return None;
    }
    let meta_id = as_str(payload.get("id"))?;
    if meta_id.to_lowercase() != session_id.to_lowercase() {
        return None;
    }
    for line in lines[1..].iter().rev() {
        let Some(event) = json_object(line) else {
            continue;
        };
        let Some(payload) = as_object(event.get("payload")) else {
            continue;
        };
        if as_str(event.get("type")) != Some("event_msg") {
            continue;
        }
        let Some(info) = as_object(payload.get("info")) else {
            continue;
        };
        if as_str(payload.get("type")) != Some("token_count") {
            continue;
        }
        let Some(last) = as_object(info.get("last_token_usage")) else {
            continue;
        };
        let (Some(input), Some(output), Some(reasoning)) = (
            plain_int(last.get("input_tokens")),
            plain_int(last.get("output_tokens")),
            plain_int(last.get("reasoning_output_tokens")),
        ) else {
            continue;
        };
        let used = input + output - reasoning;
        if used < 0 {
            continue;
        }
        let window = as_int(info.get("model_context_window")).filter(|window| *window > 0);
        return Some((used, window));
    }
    None
}

/// Line-by-line parser for `codex exec --json` JSONL output.
pub struct CodexParser {
    requested_session: Option<String>,
    session_id: Option<String>,
    usage: Usage,
    error: Option<Diagnostic>,
    error_lines: Vec<String>,
    started_tools: HashSet<String>,
    unkeyed_started_tools: HashMap<String, usize>,
}

impl CodexParser {
    pub fn new(requested_session: Option<String>) -> Self {
        CodexParser {
            requested_session,
            session_id: None,
            usage: Usage::default(),
            error: None,
            error_lines: Vec::new(),
            started_tools: HashSet::new(),
            unkeyed_started_tools: HashMap::new(),
        }
    }

    fn record_error(&mut self, error: Diagnostic) {
        if self
            .error
            .as_ref()
            .is_none_or(|current| error_precedence(&error) > error_precedence(current))
        {
            self.error = Some(error);
        }
    }

    fn handle_usage(&mut self, raw: Option<&Value>) -> Vec<Event> {
        let Some(raw) = as_object(raw) else {
            return Vec::new();
        };
        let input = as_int(raw.get("input_tokens"));
        let output = as_int(raw.get("output_tokens"));
        let cache_read = as_int(raw.get("cached_input_tokens"));
        let cache_write = as_int(raw.get("cache_write_input_tokens"));
        if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
            return Vec::new();
        }
        self.usage = Usage {
            input,
            output,
            cache_read,
            cache_write,
            ..Usage::default()
        };
        vec![Event::usage_updated(self.usage.clone())]
    }

    fn tool_name(item: &Map<String, Value>, item_type: &str) -> Option<String> {
        if item_type == "mcp_tool_call" {
            return non_empty_str(item.get("tool")).map(str::to_string);
        }
        Some(item_type.to_string())
    }

    fn track_tool_start(&mut self, item_type: &str, entity_id: &Option<String>) {
        match entity_id {
            Some(id) => {
                self.started_tools.insert(id.clone());
            }
            None => {
                *self
                    .unkeyed_started_tools
                    .entry(item_type.to_string())
                    .or_insert(0) += 1
            }
        }
    }

    fn take_start(&mut self, item_type: &str, entity_id: &Option<String>) -> bool {
        if let Some(id) = entity_id {
            return self.started_tools.remove(id);
        }
        match self.unkeyed_started_tools.get_mut(item_type) {
            None | Some(0) => false,
            Some(1) => {
                self.unkeyed_started_tools.remove(item_type);
                true
            }
            Some(count) => {
                *count -= 1;
                true
            }
        }
    }

    fn take_or_synthesize_start(
        &mut self,
        item: &Map<String, Value>,
        item_type: &str,
        entity_id: &Option<String>,
    ) -> Vec<Event> {
        if self.take_start(item_type, entity_id) {
            return Vec::new();
        }
        let events = self.handle_item_started(item);
        self.take_start(item_type, entity_id);
        events
    }

    fn handle_item_started(&mut self, item: &Map<String, Value>) -> Vec<Event> {
        let Some(item_type) = as_str(item.get("type")) else {
            return Vec::new();
        };
        let entity_id = entity_id(item);
        match item_type {
            "command_execution" => {
                self.track_tool_start(item_type, &entity_id);
                let input = match as_str(item.get("command")) {
                    Some(command) => serde_json::json!({"command": command}),
                    None => Value::Null,
                };
                vec![Event::tool_started(
                    "command_execution",
                    Activity::Command,
                    input,
                    entity_id,
                )]
            }
            "file_change" => {
                self.track_tool_start(item_type, &entity_id);
                let input = match as_array(item.get("changes")) {
                    Some(changes) => serde_json::json!({"changes": changes}),
                    None => Value::Null,
                };
                vec![Event::tool_started(
                    "file_change",
                    Activity::ToolCall,
                    input,
                    entity_id,
                )]
            }
            "mcp_tool_call" | "web_search" => {
                let Some(tool) = Self::tool_name(item, item_type) else {
                    return Vec::new();
                };
                self.track_tool_start(item_type, &entity_id);
                vec![Event::tool_started(
                    tool,
                    Activity::ToolCall,
                    Value::Null,
                    entity_id,
                )]
            }
            _ => Vec::new(),
        }
    }

    fn handle_item_completed(&mut self, item: &Map<String, Value>) -> Vec<Event> {
        let item_type = as_str(item.get("type"));
        let entity_id = entity_id(item);
        match item_type {
            Some("agent_message") => {
                let Some(text) = as_str(item.get("text")) else {
                    return Vec::new();
                };
                vec![
                    Event::message_started(entity_id.clone()),
                    Event::text_delta(text, entity_id.clone()),
                    Event::message_completed(entity_id),
                ]
            }
            Some("reasoning") => match non_empty_str(item.get("text")) {
                Some(text) => vec![Event::reasoning_delta(text, entity_id)],
                None => Vec::new(),
            },
            Some("error") => match as_str(item.get("message")) {
                Some(message) => vec![Event::notice("error", message, entity_id)],
                None => Vec::new(),
            },
            Some("command_execution") => {
                let mut events =
                    self.take_or_synthesize_start(item, "command_execution", &entity_id);
                let exit_code = as_int(item.get("exit_code"));
                let output = match as_str(item.get("aggregated_output")) {
                    Some(text) => Value::String(text.to_string()),
                    None => Value::Null,
                };
                events.push(Event::tool_completed(
                    "command_execution",
                    tool_status(item, exit_code),
                    output,
                    entity_id,
                ));
                events
            }
            Some("file_change") => {
                let mut events = self.take_or_synthesize_start(item, "file_change", &entity_id);
                events.push(Event::tool_completed(
                    "file_change",
                    tool_status(item, None),
                    Value::Null,
                    entity_id.clone(),
                ));
                events.extend(file_changes(item, &entity_id));
                events
            }
            Some(item_type @ ("mcp_tool_call" | "web_search")) => {
                let Some(tool) = Self::tool_name(item, item_type) else {
                    return Vec::new();
                };
                let mut events = self.take_or_synthesize_start(item, item_type, &entity_id);
                events.push(Event::tool_completed(
                    tool,
                    tool_status(item, None),
                    cloned_or_null(item.get("result")),
                    entity_id,
                ));
                events
            }
            _ => Vec::new(),
        }
    }
}

impl Parser for CodexParser {
    fn feed_json(&mut self, obj: &Map<String, Value>) -> ParseResult<Vec<Event>> {
        let events = match as_str(obj.get("type")) {
            Some("thread.started") => match non_empty_str(obj.get("thread_id")) {
                Some(thread_id) => {
                    self.session_id = Some(thread_id.to_string());
                    vec![Event::session_identified(thread_id)]
                }
                None => Vec::new(),
            },
            Some("turn.completed") => {
                self.error = None;
                self.handle_usage(obj.get("usage"))
            }
            Some("error") => {
                if let Some(message) = non_empty_str(obj.get("message")) {
                    self.record_error(classify_error_message(message));
                }
                Vec::new()
            }
            Some("turn.failed") => {
                if let Some(error) = as_object(obj.get("error"))
                    && let Some(message) = non_empty_str(error.get("message"))
                {
                    self.record_error(classify_error_message(message));
                }
                Vec::new()
            }
            Some("item.started") => match as_object(obj.get("item")) {
                Some(item) => self.handle_item_started(item),
                None => Vec::new(),
            },
            Some("item.completed") => match as_object(obj.get("item")) {
                Some(item) => self.handle_item_completed(item),
                None => Vec::new(),
            },
            _ => Vec::new(),
        };
        Ok(events)
    }

    fn feed_text(&mut self, line: &str, stream: Stream) -> ParseResult<Vec<Event>> {
        if stream == Stream::Stdout && !py_strip(line).is_empty() {
            self.error_lines.push(py_strip(line).to_string());
        }
        Ok(Vec::new())
    }

    fn finish(&mut self, read_back: &ReadBack) -> ParseResult<Facts> {
        let mut usage = self.usage.clone();
        let session_id = self.session_id.as_ref().or(self.requested_session.as_ref());
        if let Some(session_id) = session_id {
            let suffix = format!("-{}.jsonl", session_id.to_lowercase());
            let found = read_back.iter().find(|(path, _)| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(&suffix))
            });
            if let Some((_, data)) = found
                && let Some((used, window)) = context_from_rollout(data, session_id)
            {
                usage.context_used = Some(used);
                usage.context_window = window;
            }
        }
        Ok(Facts {
            session_id: self.session_id.clone(),
            usage,
            error: self.error.clone(),
            error_text: self.error_lines.join("\n"),
            ..Facts::default()
        })
    }
}

/// Runs `codex exec` with the prompt on stdin, in `Request.cwd`.
///
/// The driver never adds an approval or sandbox flag.
pub struct CodexDriver;

impl CliDriver for CodexDriver {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn executable(&self) -> &'static str {
        "codex"
    }

    fn launch(&self, req: &Request, exe: &Path, _tmp: &Path) -> Result<Launch, RequestError> {
        let checks = [
            reject_unsupported(req, &SUPPORTED_OPTIONS),
            reject_transport_flags(&req.args, &OWNED_FLAGS),
            reject_conflicts(req, &MODEL_FLAGS),
        ];
        if let Some(check) = checks.into_iter().flatten().next() {
            return Err(check.into());
        }
        if req.model.is_some()
            && req
                .args
                .iter()
                .any(|arg| arg.starts_with("-m") && arg.chars().count() > 2)
        {
            return Err(RequestError::new(
                ErrorCode::InvalidArgs,
                "args flag '-m' conflicts with the model option",
            ));
        }
        if let Some(token) = cd_flag(&req.args) {
            return Err(RequestError::new(
                ErrorCode::InvalidArgs,
                format!(
                    "args cannot set the working directory ({}); use Request.cwd",
                    py_repr(token)
                ),
            ));
        }
        if req.reasoning.is_some() && has_reasoning_conflict(&req.args) {
            return Err(RequestError::new(
                ErrorCode::InvalidArgs,
                "args config 'model_reasoning_effort' conflicts with the reasoning option",
            ));
        }

        let mut argv: Vec<String> = vec![
            exe.to_string_lossy().into_owned(),
            "exec".into(),
            "--json".into(),
        ];
        if let Some(model) = &req.model {
            argv.extend(["--model".to_string(), model.clone()]);
        }
        if let Some(reasoning) = &req.reasoning {
            argv.extend([
                "-c".to_string(),
                format!("model_reasoning_effort={}", toml_string(reasoning)),
            ]);
        }
        argv.extend(req.args.iter().cloned());
        if let Some(session_id) = req.session_id.as_deref().filter(|id| !id.is_empty()) {
            // Options go before `resume`: the subcommand rejects exec options such as --profile and --sandbox.
            argv.extend(["resume".to_string(), session_id.to_string()]);
        }
        argv.push("-".to_string());
        Ok(Launch {
            argv,
            stdin: Some(req.prompt.clone().into_bytes()),
            read_back: Vec::new(),
        })
    }

    fn parser(&self, req: &Request) -> ParseResult<Box<dyn Parser>> {
        Ok(Box::new(CodexParser::new(req.session_id.clone())))
    }

    fn post_exit_read_back(
        &self,
        req: &Request,
        session_id: Option<&str>,
    ) -> ParseResult<HashMap<PathBuf, Vec<u8>>> {
        let Some(session_id) = session_id.filter(|id| UUID_RE.is_match(id)) else {
            return Ok(HashMap::new());
        };
        let find = || -> std::io::Result<Option<(PathBuf, Vec<u8>)>> {
            let Some(home) = codex_home(req) else {
                return Ok(None);
            };
            let sessions = home.join("sessions");
            if !fs::symlink_metadata(&sessions)?.file_type().is_dir() {
                return Ok(None);
            }
            let Some(path) = find_rollout(&sessions, &session_id.to_lowercase())? else {
                return Ok(None);
            };
            Ok(read_rollout(&path)?.map(|data| (path, data)))
        };
        Ok(find().ok().flatten().into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::replay_usage_fixture;
    use crate::events::Event;
    use crate::types::Usage;

    /// Expected values come from the Python library `coding_agent_cli` 0.3.0: the parser replays
    /// `server/tests/fixtures/usage/codex.jsonl` line by line with `feed_json` or `feed_text`.
    #[test]
    fn the_usage_fixture_yields_the_python_events_and_facts() {
        let (events, facts) = replay_usage_fixture("codex", &mut CodexParser::new(None));
        let expected_events = vec![
            Event::session_identified("00000000-0000-0000-0000-000000000000"),
            Event::message_started(Some("item_1".to_string())),
            Event::text_delta("Turn 1 reply", Some("item_1".to_string())),
            Event::message_completed(Some("item_1".to_string())),
            Event::usage_updated(Usage {
                input: Some(10000),
                output: Some(20),
                cache_read: Some(2000),
                cache_write: Some(500),
                context_used: None,
                context_window: None,
            }),
            Event::message_started(Some("item_2".to_string())),
            Event::text_delta("Turn 2 reply", Some("item_2".to_string())),
            Event::message_completed(Some("item_2".to_string())),
            Event::usage_updated(Usage {
                input: Some(12000),
                output: Some(30),
                cache_read: Some(8000),
                cache_write: Some(300),
                context_used: None,
                context_window: None,
            }),
        ];
        assert_eq!(events.len(), expected_events.len());
        for (index, (actual, expected)) in events.iter().zip(&expected_events).enumerate() {
            assert_eq!(actual, expected, "event {index}");
        }
        assert_eq!(
            facts,
            Facts {
                final_text: None,
                session_id: Some("00000000-0000-0000-0000-000000000000".to_string()),
                model: None,
                usage: Usage {
                    input: Some(12000),
                    output: Some(30),
                    cache_read: Some(8000),
                    cache_write: Some(300),
                    context_used: None,
                    context_window: None
                },
                cost_usd: None,
                num_turns: None,
                stop_reason: None,
                error: None,
                error_text: String::new(),
            }
        );
    }
}
