//! Port of `coding_agent_cli/_drivers/agy.py`: the Agy CLI driver. It reads stream-json on stdout, finds the
//! session ID in a temporary log file, and sends the prompt on stdin.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::common::{as_int, as_object, as_str, cloned_or_null, is_truthy, non_empty_str};
use crate::args::{py_repr, reject_conflicts, reject_transport_flags, reject_unsupported};
use crate::classify::keyword_code;
use crate::driver::{CliDriver, Facts, Launch, ParseResult, Parser, ReadBack, RequestError};
use crate::events::{Activity, Event, Stream, ToolStatus};
use crate::types::{Diagnostic, ErrorCode, Request, Usage, py_strip};

/// The `CreateProcess` limit for one command line, in characters.
pub const WINDOWS_COMMAND_LINE_LIMIT_CHARS: usize = 32767;
const MAX_ERROR_LINES: usize = 50;
const ERROR_STATUS: &str = "ERROR";
// agy 1.5.9 rejects CLI-answered slash commands such as /help in stream-json input mode.
const STREAM_INPUT_REJECTED: &str = "unavailable with --input-format stream-json";

const OWNED_FLAGS: [&str; 10] = [
    "--output-format",
    "--input-format",
    "--log-file",
    "--conversation",
    "--new-project",
    "--print",
    "-p",
    "--prompt",
    "--continue",
    "-c",
];
const SUPPORTED_PORTABLE: [&str; 2] = ["model", "reasoning"];
const PORTABLE_CONFLICTS: [(&str, &[&str]); 2] =
    [("model", &["--model"]), ("reasoning", &["--effort"])];

static CONVERSATION_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:Created|Streaming) conversation ([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})")
        .expect("valid regex")
});

fn is_command_tool(name: &str) -> bool {
    name == "run_command"
}

/// A JSON string as Python `json.dumps` writes it with `ensure_ascii=True`.
fn py_json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(ch),
            _ => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// Python `str(value)` for a JSON value.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => py_repr_value(other),
    }
}

fn py_repr_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() => format!("{float:?}"),
            _ => number.to_string(),
        },
        Value::String(text) => py_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_repr_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(object) => format!(
            "{{{}}}",
            object
                .iter()
                .map(|(key, item)| format!("{}: {}", py_repr(key), py_repr_value(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Reject a prompt that cannot be sent as one UTF-8 JSON line. A Rust string is always valid UTF-8.
fn validate_prompt(prompt: &str) -> Result<(), RequestError> {
    if prompt.contains('\0') {
        return Err(RequestError::new(
            ErrorCode::InvalidPrompt,
            "prompt cannot contain NUL bytes",
        ));
    }
    Ok(())
}

/// The Windows command line of `argv`, quoted like Python `subprocess.list2cmdline`.
pub fn list2cmdline(argv: &[String]) -> String {
    let mut result = String::new();
    for (index, arg) in argv.iter().enumerate() {
        if index > 0 {
            result.push(' ');
        }
        let need_quote = arg.contains(' ') || arg.contains('\t') || arg.is_empty();
        if need_quote {
            result.push('"');
        }
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    result.push_str(&"\\".repeat(backslashes * 2));
                    backslashes = 0;
                    result.push_str("\\\"");
                }
                _ => {
                    result.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    result.push(ch);
                }
            }
        }
        result.push_str(&"\\".repeat(backslashes));
        if need_quote {
            result.push_str(&"\\".repeat(backslashes));
            result.push('"');
        }
    }
    result
}

/// On Windows, reject an argv whose command line exceeds the `CreateProcess` limit.
fn validate_command_line(argv: &[String], windows: bool) -> Result<(), RequestError> {
    if !windows {
        return Ok(());
    }
    let chars = list2cmdline(argv).chars().count();
    if chars > WINDOWS_COMMAND_LINE_LIMIT_CHARS {
        return Err(RequestError::new(
            ErrorCode::InvalidPrompt,
            format!(
                "agy command line is {chars} characters, above the Windows limit of {WINDOWS_COMMAND_LINE_LIMIT_CHARS}"
            ),
        ));
    }
    Ok(())
}

fn step_key(update: &Map<String, Value>) -> Option<i64> {
    match update.get("step_index") {
        Some(Value::Number(number)) => number.as_i64(),
        _ => None,
    }
}

/// The first truthy value of `first` and `second` as text, or an empty string.
fn first_truthy_text(first: Option<&Value>, second: Option<&Value>) -> String {
    [first, second]
        .into_iter()
        .find(|value| is_truthy(*value))
        .flatten()
        .map(py_str)
        .unwrap_or_default()
}

/// Parser for `agy --output-format stream-json` output.
pub struct AgyParser {
    requested_session: String,
    model: Option<String>,
    saw_json: bool,
    plain_started: bool,
    active_message_step: Option<i64>,
    active_tools: HashMap<i64, String>,
    error_lines: VecDeque<String>,
    status: String,
    result_error: String,
    final_text: Option<String>,
    stop_reason: Option<String>,
    seen_usage: bool,
    input_total: i64,
    output_total: i64,
    cache_read_total: i64,
    context_used: Option<i64>,
    usage: Usage,
}

impl AgyParser {
    pub fn new(requested_session: Option<String>) -> Self {
        AgyParser {
            requested_session: requested_session.unwrap_or_default(),
            model: None,
            saw_json: false,
            plain_started: false,
            active_message_step: None,
            active_tools: HashMap::new(),
            error_lines: VecDeque::new(),
            status: String::new(),
            result_error: String::new(),
            final_text: None,
            stop_reason: None,
            seen_usage: false,
            input_total: 0,
            output_total: 0,
            cache_read_total: 0,
            context_used: None,
            usage: Usage::default(),
        }
    }

    fn build_usage(&self) -> Usage {
        let seen = self.seen_usage;
        Usage {
            input: seen.then_some(self.input_total),
            output: seen.then_some(self.output_total),
            cache_read: seen.then_some(self.cache_read_total),
            context_used: self.context_used,
            ..Usage::default()
        }
    }

    fn handle_usage(&mut self, usage: Option<&Value>, cumulative: bool, events: &mut Vec<Event>) {
        let Some(usage) = as_object(usage) else {
            return;
        };
        let raw_in = as_int(usage.get("input_tokens"));
        let raw_out = as_int(usage.get("output_tokens"));
        let cache_read = as_int(usage.get("cache_read_tokens"));
        if raw_in.is_none() && raw_out.is_none() && cache_read.is_none() {
            return;
        }
        self.seen_usage = true;
        // input_tokens excludes cache_read_tokens. The recorded shell fixture has total_tokens 2235, which is
        // input_tokens 2169 plus output_tokens 66, and cache_read_tokens is 7947.
        let input = raw_in.unwrap_or(0) + cache_read.unwrap_or(0);
        if cumulative {
            self.input_total = input;
            self.output_total = raw_out.unwrap_or(0);
            self.cache_read_total = cache_read.unwrap_or(0);
        } else {
            self.input_total += input;
            self.output_total += raw_out.unwrap_or(0);
            self.cache_read_total += cache_read.unwrap_or(0);
            if [raw_in, cache_read, raw_out]
                .iter()
                .any(|value| value.is_some_and(|value| value > 0))
            {
                self.context_used = Some(input + raw_out.unwrap_or(0));
            }
        }
        self.usage = self.build_usage();
        events.push(Event::usage_updated(self.usage.clone()));
    }

    fn handle_agent_response(&mut self, update: &Map<String, Value>, events: &mut Vec<Event>) {
        let key = step_key(update);
        if let Some(delta) = non_empty_str(update.get("text_delta")) {
            if self.active_message_step.is_none() || self.active_message_step != key {
                if self.active_message_step.is_some() {
                    events.push(Event::message_completed(None));
                }
                events.push(Event::message_started(None));
                self.active_message_step = Some(key.unwrap_or(-1));
            }
            events.push(Event::text_delta(delta, None));
        }
        if as_str(update.get("state")) == Some("DONE")
            && let Some(active) = self.active_message_step
            && (key.is_none() || Some(active) == key)
        {
            events.push(Event::message_completed(None));
            self.active_message_step = None;
        }
    }

    fn handle_tool(&mut self, update: &Map<String, Value>, events: &mut Vec<Event>) {
        let empty = Map::new();
        let tool_info = as_object(update.get("tool_info")).unwrap_or(&empty);
        let key = step_key(update);
        let entity_id = key.map(|key| key.to_string());
        let state = as_str(update.get("state"));
        if state == Some("ACTIVE") {
            if key.is_some_and(|key| self.active_tools.contains_key(&key)) {
                return;
            }
            let tool_name = first_truthy_text(update.get("tool_name"), tool_info.get("name"));
            if let Some(key) = key {
                self.active_tools.insert(key, tool_name.clone());
            }
            let activity = if is_command_tool(&tool_name) {
                Activity::Command
            } else {
                Activity::ToolCall
            };
            events.push(Event::tool_started(
                tool_name,
                activity,
                cloned_or_null(tool_info.get("parameters")),
                entity_id,
            ));
        } else if state == Some("DONE")
            || key.is_some_and(|key| self.active_tools.contains_key(&key))
        {
            // Any other terminal state closes the started step. Its meaning is unproven, so it maps to unknown.
            let started_name = key.and_then(|key| self.active_tools.remove(&key));
            let tool_name = started_name.unwrap_or_else(|| {
                first_truthy_text(update.get("tool_name"), tool_info.get("name"))
            });
            let has_unevidenced_status = [update, tool_info].iter().any(|payload| {
                ["error", "status"]
                    .iter()
                    .any(|name| payload.contains_key(*name))
            });
            let status = if has_unevidenced_status || state != Some("DONE") {
                ToolStatus::Unknown
            } else {
                ToolStatus::Completed
            };
            events.push(Event::tool_completed(
                tool_name,
                status,
                cloned_or_null(tool_info.get("output")),
                entity_id,
            ));
        }
    }
}

impl Parser for AgyParser {
    fn feed_json(&mut self, obj: &Map<String, Value>) -> ParseResult<Vec<Event>> {
        let mut events = Vec::new();
        if !self.saw_json && self.plain_started {
            events.push(Event::message_completed(None));
            self.plain_started = false;
        }
        self.saw_json = true;

        match as_str(obj.get("event")) {
            Some("init") => {
                if let Some(init) = as_object(obj.get("init"))
                    && let Some(model) = non_empty_str(init.get("model"))
                {
                    self.model = Some(model.to_string());
                }
            }
            Some("step_update") => {
                if let Some(update) = as_object(obj.get("step_update")) {
                    match as_str(update.get("step_type")) {
                        Some("agent_response") => self.handle_agent_response(update, &mut events),
                        Some("tool") => self.handle_tool(update, &mut events),
                        _ => {}
                    }
                    if as_str(update.get("state")) == Some("DONE") {
                        self.handle_usage(update.get("usage"), false, &mut events);
                    }
                }
            }
            Some("result") => {
                if let Some(result) = as_object(obj.get("result")) {
                    if let Some(response) = non_empty_str(result.get("response")) {
                        self.final_text = Some(response.to_string());
                    }
                    if let Some(status) = as_str(result.get("status")) {
                        self.status = status.to_string();
                    }
                    if let Some(error) = non_empty_str(result.get("error")) {
                        self.result_error = error.to_string();
                    }
                    if let Some(reason) = non_empty_str(result.get("finished_reason")) {
                        self.stop_reason = Some(reason.to_string());
                    }
                    self.handle_usage(result.get("usage"), true, &mut events);
                }
            }
            _ => {}
        }
        Ok(events)
    }

    fn feed_text(&mut self, line: &str, stream: Stream) -> ParseResult<Vec<Event>> {
        let mut events = Vec::new();
        if stream == Stream::Stderr {
            let stripped = py_strip(line);
            if !stripped.is_empty() {
                if self.error_lines.len() == MAX_ERROR_LINES {
                    self.error_lines.pop_front();
                }
                self.error_lines.push_back(stripped.to_string());
            }
            return Ok(events);
        }
        if !self.saw_json {
            if self.plain_started {
                events.push(Event::text_delta(format!("\n{line}"), None));
            } else {
                events.push(Event::message_started(None));
                self.plain_started = true;
                events.push(Event::text_delta(line, None));
            }
        }
        // Mixed structured and plain stdout is unsupported. Structured output takes precedence.
        Ok(events)
    }

    fn finish(&mut self, read_back: &ReadBack) -> ParseResult<Facts> {
        let mut session_id: Option<String> = None;
        for (_, data) in read_back.iter() {
            let log_text = String::from_utf8_lossy(data);
            if let Some(found) = CONVERSATION_ID_RE.captures(&log_text) {
                session_id = Some(found[1].to_string());
                break;
            }
        }
        if session_id.is_none() && !self.requested_session.is_empty() {
            session_id = Some(self.requested_session.clone());
        }

        let error_text = std::iter::once(self.result_error.as_str())
            .chain(self.error_lines.iter().map(String::as_str))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let mut error = None;
        // Only SUCCESS and ERROR are evidenced. Other statuses stay uninterpreted.
        if self.status == ERROR_STATUS {
            let code = if self.result_error.contains(STREAM_INPUT_REJECTED) {
                ErrorCode::InvalidPrompt
            } else {
                keyword_code(&error_text).unwrap_or(ErrorCode::ExecutionError)
            };
            let message = if self.result_error.is_empty() {
                format!("agy reported status {}", self.status)
            } else {
                self.result_error.clone()
            };
            error = Some(Diagnostic::new(code, message));
        }

        Ok(Facts {
            final_text: self.final_text.clone(),
            session_id,
            model: self.model.clone(),
            usage: self.usage.clone(),
            stop_reason: self.stop_reason.clone(),
            error,
            error_text,
            ..Facts::default()
        })
    }
}

/// Runs `agy --print=` with the prompt on stdin. It never adds a permission flag.
pub struct AgyDriver;

impl CliDriver for AgyDriver {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn executable(&self) -> &'static str {
        "agy"
    }

    fn launch(&self, req: &Request, exe: &Path, tmp: &Path) -> Result<Launch, RequestError> {
        validate_prompt(&req.prompt)?;
        let checks = [
            reject_unsupported(req, &SUPPORTED_PORTABLE),
            reject_transport_flags(&req.args, &OWNED_FLAGS),
            reject_conflicts(req, &PORTABLE_CONFLICTS),
        ];
        if let Some(check) = checks.into_iter().flatten().next() {
            return Err(check.into());
        }

        let log_path = tmp.join("agy.log");
        let mut argv: Vec<String> = vec![
            exe.to_string_lossy().into_owned(),
            "--output-format".into(),
            "stream-json".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--log-file".into(),
            log_path.to_string_lossy().into_owned(),
        ];
        match req.session_id.as_deref().filter(|id| !id.is_empty()) {
            Some(session_id) => argv.extend(["--conversation".to_string(), session_id.to_string()]),
            None => argv.push("--new-project".to_string()),
        }
        if let Some(model) = &req.model {
            argv.extend(["--model".to_string(), model.clone()]);
        }
        if let Some(reasoning) = &req.reasoning {
            argv.extend(["--effort".to_string(), reasoning.clone()]);
        }
        argv.extend(req.args.iter().cloned());
        // Keep --print= last so no caller arg can take it as a flag value.
        argv.push("--print=".to_string());
        validate_command_line(&argv, cfg!(windows))?;
        let payload = format!(
            "{{\"event\": \"user\", \"message\": {{\"content\": [{{\"type\": \"text\", \"text\": {}}}]}}}}\n",
            py_json_string(&req.prompt)
        );
        Ok(Launch {
            argv,
            stdin: Some(payload.into_bytes()),
            read_back: vec![log_path],
        })
    }

    fn parser(&self, req: &Request) -> ParseResult<Box<dyn Parser>> {
        Ok(Box::new(AgyParser::new(req.session_id.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::replay_usage_fixture;
    use crate::events::Event;
    use crate::types::Usage;

    /// Port of `test_agy_tool_start_and_completion_map_to_the_same_entity_id` of `test_drivers.py`.
    #[test]
    fn agy_tool_start_and_completion_map_to_the_same_entity_id() {
        let mut parser = AgyParser::new(None);
        let lines = [
            serde_json::json!({"event": "step_update", "step_update": {"step_index": 2, "step_type": "tool",
                "state": "ACTIVE", "tool_name": "run_command", "tool_info": {"name": "run_command"}}}),
            serde_json::json!({"event": "step_update", "step_update": {"step_index": 2, "step_type": "tool",
                "state": "DONE", "tool_info": {"output": "hi\n"}}}),
        ];
        let mut rows = Vec::new();
        for line in &lines {
            let events = parser.feed_json(line.as_object().unwrap()).unwrap();
            rows.extend(
                events
                    .into_iter()
                    .filter(|event| event.kind().starts_with("tool.")),
            );
        }
        let kinds: Vec<&str> = rows.iter().map(|event| event.kind()).collect();
        assert_eq!(kinds, ["tool.started", "tool.completed"]);
        let (first, second) = (rows[0].entity_id(), rows[1].entity_id());
        assert!(first.is_some_and(|id| !id.is_empty()));
        assert_eq!(first, second);
    }

    /// Expected values come from the Python library `coding_agent_cli` 0.3.0: the parser replays
    /// `server/tests/fixtures/usage/agy.jsonl` line by line with `feed_json` or `feed_text`.
    #[test]
    fn the_usage_fixture_yields_the_python_events_and_facts() {
        let (events, facts) = replay_usage_fixture("agy", &mut AgyParser::new(None));
        let expected_events = vec![
            Event::message_started(None),
            Event::text_delta("Step 1\n", None),
            Event::text_delta("\n", None),
            Event::message_completed(None),
            Event::usage_updated(Usage {
                input: Some(9072),
                output: Some(118),
                cache_read: Some(0),
                cache_write: None,
                context_used: Some(9190),
                context_window: None,
            }),
            Event::message_started(None),
            Event::text_delta("Step 2\n", None),
            Event::text_delta("\n", None),
            Event::message_completed(None),
            Event::usage_updated(Usage {
                input: Some(15072),
                output: Some(168),
                cache_read: Some(1000),
                cache_write: None,
                context_used: Some(6050),
                context_window: None,
            }),
            Event::usage_updated(Usage {
                input: Some(15072),
                output: Some(168),
                cache_read: Some(1000),
                cache_write: None,
                context_used: Some(6050),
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
                final_text: Some("Step 1\nStep 2\n".to_string()),
                session_id: None,
                model: None,
                usage: Usage {
                    input: Some(15072),
                    output: Some(168),
                    cache_read: Some(1000),
                    cache_write: None,
                    context_used: Some(6050),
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
