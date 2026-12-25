//! Port of `coding_agent_cli/_drivers/claude.py`: the Claude Code CLI driver, which reads print-mode
//! stream-json output.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

use super::common::{
    as_array, as_int, as_number, as_object, as_str, cloned_or_null, is_truthy, non_empty_str,
};
use crate::args::{reject_conflicts, reject_transport_flags, reject_unsupported};
use crate::classify::http_status_code;
use crate::driver::{CliDriver, Facts, Launch, ParseResult, Parser, ReadBack, RequestError};
use crate::events::{Activity, Event, Evidence, FileChange, Stream, ToolStatus};
use crate::types::{Diagnostic, ErrorCode, Request, Usage, py_strip};

const OWNED_FLAGS: [&str; 6] = [
    "-p",
    "--print",
    "--output-format",
    "--verbose",
    "--include-partial-messages",
    "--resume",
];
const PORTABLE_FLAGS: [(&str, &[&str]); 3] = [
    ("model", &["--model"]),
    ("reasoning", &["--effort"]),
    ("system_prompt", &["--system-prompt"]),
];
const SUPPORTED: [&str; 3] = ["model", "reasoning", "system_prompt"];
const ANONYMOUS_MESSAGE: &str = "__anon__";

fn file_tool_change(tool: &str) -> Option<FileChange> {
    match tool {
        "Edit" | "MultiEdit" | "NotebookEdit" => Some(FileChange::Modified),
        "Write" => Some(FileChange::Unknown),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TurnTokens {
    base_input: i64,
    cache_write: i64,
    cache_read: i64,
    output: i64,
}

fn parse_usage(raw: Option<&Value>) -> Option<TurnTokens> {
    let raw = as_object(raw)?;
    let input = as_int(raw.get("input_tokens"));
    let output = as_int(raw.get("output_tokens"));
    let cache_write = as_int(raw.get("cache_creation_input_tokens"));
    let cache_read = as_int(raw.get("cache_read_input_tokens"));
    if input.is_none() && output.is_none() && cache_write.is_none() && cache_read.is_none() {
        return None;
    }
    Some(TurnTokens {
        base_input: input.unwrap_or(0),
        cache_write: cache_write.unwrap_or(0),
        cache_read: cache_read.unwrap_or(0),
        output: output.unwrap_or(0),
    })
}

fn file_path_for_tool(tool_name: &str, tool_input: &Value) -> Option<String> {
    let input = tool_input.as_object()?;
    let keys: &[&str] = if tool_name == "NotebookEdit" {
        &["notebook_path", "file_path"]
    } else {
        &["file_path"]
    };
    keys.iter()
        .find_map(|key| non_empty_str(input.get(*key)))
        .map(str::to_string)
}

/// Text that was streamed for each content block of each message, in insertion order.
type BlockText = HashMap<String, Vec<(i64, String)>>;

/// Return the suffix of `full_text` not yet emitted for any content block of the message.
fn dedup_delta(streamed: &mut BlockText, msg_key: &str, full_text: &str) -> String {
    if full_text.is_empty() {
        return String::new();
    }
    let blocks = streamed.entry(msg_key.to_string()).or_default();
    for (_, already) in blocks.iter_mut() {
        if !already.is_empty() && full_text.starts_with(already.as_str()) {
            let delta = full_text[already.len()..].to_string();
            *already = full_text.to_string();
            return delta;
        }
    }
    let key = -(blocks.len() as i64) - 1;
    blocks.push((key, full_text.to_string()));
    full_text.to_string()
}

fn append_block_text(streamed: &mut BlockText, msg_key: &str, index: i64, text: &str) {
    let blocks = streamed.entry(msg_key.to_string()).or_default();
    match blocks.iter_mut().find(|(key, _)| *key == index) {
        Some((_, existing)) => existing.push_str(text),
        None => blocks.push((index, text.to_string())),
    }
}

fn error_message_from_result(obj: &Map<String, Value>) -> String {
    if let Some(errors) = as_array(obj.get("errors")) {
        let parts: Vec<&str> = errors
            .iter()
            .filter_map(|item| item.as_str())
            .filter(|item| !py_strip(item).is_empty())
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    match as_str(obj.get("result")) {
        Some(result) if !py_strip(result).is_empty() => py_strip(result).to_string(),
        _ => String::new(),
    }
}

/// A tool_use block that the stream has opened: id, name, and the pieces of its JSON input.
struct ToolBlock {
    id: String,
    name: String,
    chunks: Vec<String>,
}

/// Parser for Claude Code `--output-format stream-json --verbose --include-partial-messages`.
pub struct ClaudeParser {
    requested_session: Option<String>,
    session_id: Option<String>,
    model: Option<String>,
    active_message_id: Option<String>,
    message_open: bool,
    streamed_text: BlockText,
    streamed_thinking: BlockText,
    pending_tools: HashMap<String, (String, Value)>,
    seen_tools: HashSet<String>,
    tool_blocks: HashMap<i64, ToolBlock>,
    message_usage: HashMap<String, TurnTokens>,
    total_usage: Option<TurnTokens>,
    latest_context_used: Option<i64>,
    context_window: Option<i64>,
    cost_usd: Option<f64>,
    num_turns: Option<i64>,
    stop_reason: Option<String>,
    final_text: Option<String>,
    error: Option<Diagnostic>,
    error_text: String,
}

impl ClaudeParser {
    pub fn new(requested_session: Option<String>) -> Self {
        ClaudeParser {
            requested_session,
            session_id: None,
            model: None,
            active_message_id: None,
            message_open: false,
            streamed_text: HashMap::new(),
            streamed_thinking: HashMap::new(),
            pending_tools: HashMap::new(),
            seen_tools: HashSet::new(),
            tool_blocks: HashMap::new(),
            message_usage: HashMap::new(),
            total_usage: None,
            latest_context_used: None,
            context_window: None,
            cost_usd: None,
            num_turns: None,
            stop_reason: None,
            final_text: None,
            error: None,
            error_text: String::new(),
        }
    }

    fn record_model(&mut self, value: Option<&Value>) {
        if let Some(model) = non_empty_str(value).filter(|model| *model != "<synthetic>") {
            self.model = Some(model.to_string());
        }
    }

    fn msg_key(msg_id: Option<&str>) -> String {
        match msg_id {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => ANONYMOUS_MESSAGE.to_string(),
        }
    }

    fn close_open_message(&mut self, events: &mut Vec<Event>) {
        if self.message_open {
            events.push(Event::message_completed(self.active_message_id.take()));
            self.message_open = false;
        }
    }

    fn record_usage(
        &mut self,
        msg_key: String,
        raw_usage: Option<&Value>,
        events: &mut Vec<Event>,
    ) {
        let Some(tokens) = parse_usage(raw_usage) else {
            return;
        };
        self.message_usage.insert(msg_key, tokens);
        self.latest_context_used =
            Some(tokens.base_input + tokens.cache_write + tokens.cache_read + tokens.output);
        events.push(Event::usage_updated(self.snapshot_usage()));
    }

    fn snapshot_usage(&self) -> Usage {
        if let Some(total) = self.total_usage {
            return Usage {
                input: Some(total.base_input + total.cache_write + total.cache_read),
                output: Some(total.output),
                cache_read: Some(total.cache_read),
                cache_write: Some(total.cache_write),
                context_used: self.latest_context_used,
                context_window: self.context_window,
            };
        }
        if self.message_usage.is_empty() {
            return Usage {
                context_window: self.context_window,
                ..Usage::default()
            };
        }
        let sum = |pick: fn(&TurnTokens) -> i64| self.message_usage.values().map(pick).sum::<i64>();
        let (base_in, cache_write, cache_read, output) = (
            sum(|t| t.base_input),
            sum(|t| t.cache_write),
            sum(|t| t.cache_read),
            sum(|t| t.output),
        );
        Usage {
            input: Some(base_in + cache_write + cache_read),
            output: Some(output),
            cache_read: Some(cache_read),
            cache_write: Some(cache_write),
            context_used: self.latest_context_used,
            context_window: self.context_window,
        }
    }

    fn handle_stream_event(&mut self, event: &Map<String, Value>, events: &mut Vec<Event>) {
        match as_str(event.get("type")) {
            Some("message_start") => {
                self.close_open_message(events);
                let message = as_object(event.get("message"));
                self.active_message_id = message
                    .and_then(|message| non_empty_str(message.get("id")))
                    .map(str::to_string);
                self.message_open = true;
                self.tool_blocks.clear();
                events.push(Event::message_started(self.active_message_id.clone()));
                if let Some(message) = message {
                    self.record_model(message.get("model"));
                    let key = Self::msg_key(self.active_message_id.as_deref());
                    self.record_usage(key, message.get("usage"), events);
                }
            }
            Some("content_block_start") => {
                let block = as_object(event.get("content_block"));
                let raw_index = event.get("index").and_then(Value::as_i64);
                if let (Some(block), Some(index)) = (block, raw_index)
                    && as_str(block.get("type")) == Some("tool_use")
                    && let (Some(id), Some(name)) = (
                        non_empty_str(block.get("id")),
                        non_empty_str(block.get("name")),
                    )
                {
                    self.tool_blocks.insert(
                        index,
                        ToolBlock {
                            id: id.to_string(),
                            name: name.to_string(),
                            chunks: Vec::new(),
                        },
                    );
                }
            }
            Some("content_block_stop") => {
                let Some(block) = event
                    .get("index")
                    .and_then(Value::as_i64)
                    .and_then(|index| self.tool_blocks.remove(&index))
                else {
                    return;
                };
                if self.seen_tools.contains(&block.id) {
                    return;
                }
                // Malformed or too deeply nested input leaves the start to the assistant record.
                let Ok(tool_input) = serde_json::from_str::<Value>(&block.chunks.concat()) else {
                    return;
                };
                if tool_input.is_object() {
                    self.start_tool(Some(&block.id), &block.name, tool_input, events);
                }
            }
            Some("content_block_delta") => self.handle_block_delta(event, events),
            Some("message_delta") => {
                if let Some(delta) = as_object(event.get("delta"))
                    && let Some(reason) = non_empty_str(delta.get("stop_reason"))
                {
                    self.stop_reason = Some(reason.to_string());
                }
                let key = Self::msg_key(self.active_message_id.as_deref());
                self.record_usage(key, event.get("usage"), events);
            }
            Some("message_stop") => self.close_open_message(events),
            _ => {}
        }
    }

    fn handle_block_delta(&mut self, event: &Map<String, Value>, events: &mut Vec<Event>) {
        let Some(delta) = as_object(event.get("delta")) else {
            return;
        };
        let index = event.get("index").and_then(Value::as_i64).unwrap_or(0);
        match as_str(delta.get("type")) {
            Some("text_delta") => {
                if let Some(text) = non_empty_str(delta.get("text")) {
                    if !self.message_open {
                        self.message_open = true;
                        events.push(Event::message_started(self.active_message_id.clone()));
                    }
                    let key = Self::msg_key(self.active_message_id.as_deref());
                    append_block_text(&mut self.streamed_text, &key, index, text);
                    events.push(Event::text_delta(text, self.active_message_id.clone()));
                }
            }
            Some("input_json_delta") => {
                if let Some(partial) = as_str(delta.get("partial_json"))
                    && let Some(block) = self.tool_blocks.get_mut(&index)
                {
                    block.chunks.push(partial.to_string());
                }
            }
            Some("thinking_delta") => {
                if let Some(thinking) = non_empty_str(delta.get("thinking")) {
                    let key = Self::msg_key(self.active_message_id.as_deref());
                    append_block_text(&mut self.streamed_thinking, &key, index, thinking);
                    events.push(Event::reasoning_delta(
                        thinking,
                        self.active_message_id.clone(),
                    ));
                }
            }
            _ => {}
        }
    }

    fn start_tool(
        &mut self,
        tid: Option<&str>,
        tool_name: &str,
        tool_input: Value,
        events: &mut Vec<Event>,
    ) {
        if let Some(tid) = tid {
            self.seen_tools.insert(tid.to_string());
            self.pending_tools
                .insert(tid.to_string(), (tool_name.to_string(), tool_input.clone()));
        }
        let activity = if tool_name == "Bash" {
            Activity::Command
        } else {
            Activity::ToolCall
        };
        events.push(Event::tool_started(
            tool_name,
            activity,
            tool_input,
            tid.map(str::to_string),
        ));
    }

    fn handle_assistant(&mut self, obj: &Map<String, Value>, events: &mut Vec<Event>) {
        let Some(message) = as_object(obj.get("message")) else {
            return;
        };
        self.record_model(message.get("model"));
        let msg_id = non_empty_str(message.get("id")).map(str::to_string);
        let msg_key = Self::msg_key(msg_id.as_deref());
        let mut opened_here = false;
        if !self.message_open {
            self.active_message_id = msg_id.clone();
            self.message_open = true;
            opened_here = true;
            events.push(Event::message_started(msg_id.clone()));
        }

        let mut first_text = String::new();
        if let Some(content) = as_array(message.get("content")) {
            for block in content.iter().filter_map(Value::as_object) {
                match as_str(block.get("type")) {
                    Some("text") => {
                        if let Some(text) = as_str(block.get("text")) {
                            if first_text.is_empty() {
                                first_text = text.to_string();
                            }
                            let delta = dedup_delta(&mut self.streamed_text, &msg_key, text);
                            if !delta.is_empty() {
                                events.push(Event::text_delta(delta, msg_id.clone()));
                            }
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = as_str(block.get("thinking")) {
                            let delta =
                                dedup_delta(&mut self.streamed_thinking, &msg_key, thinking);
                            if !delta.is_empty() {
                                events.push(Event::reasoning_delta(delta, msg_id.clone()));
                            }
                        }
                    }
                    Some("tool_use") => {
                        // Fallback start: the streamed tool_use input was absent, malformed, or not yet closed.
                        if let Some(tool_name) = non_empty_str(block.get("name")) {
                            let tid = non_empty_str(block.get("id"));
                            if tid.is_some_and(|tid| self.seen_tools.contains(tid)) {
                                continue;
                            }
                            self.start_tool(
                                tid,
                                tool_name,
                                cloned_or_null(block.get("input")),
                                events,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        if opened_here {
            self.close_open_message(events);
        }

        // Synthetic API error assistant records.
        match as_str(obj.get("error")) {
            Some("authentication_failed") => {
                let text = if first_text.is_empty() {
                    "authentication failed"
                } else {
                    &first_text
                };
                self.error = Some(Diagnostic::new(ErrorCode::Auth, text));
            }
            Some("model_not_found") => {
                let text = if first_text.is_empty() {
                    "model not found"
                } else {
                    &first_text
                };
                self.error = Some(Diagnostic::new(ErrorCode::InvalidModel, text));
            }
            _ => {}
        }
    }

    fn handle_user(&mut self, obj: &Map<String, Value>, events: &mut Vec<Event>) {
        let Some(message) = as_object(obj.get("message")) else {
            return;
        };
        let Some(content) = as_array(message.get("content")) else {
            return;
        };
        for block in content.iter().filter_map(Value::as_object) {
            if as_str(block.get("type")) != Some("tool_result") {
                continue;
            }
            let tid = non_empty_str(block.get("tool_use_id"));
            let mut tool_name = "unknown".to_string();
            let mut tool_input = Value::Null;
            if let Some(pending) = tid.and_then(|tid| self.pending_tools.remove(tid)) {
                (tool_name, tool_input) = pending;
            }
            let is_error = block.get("is_error") == Some(&Value::Bool(true));
            let status = if is_error {
                ToolStatus::Error
            } else {
                ToolStatus::Completed
            };
            events.push(Event::tool_completed(
                tool_name.clone(),
                status,
                cloned_or_null(block.get("content")),
                tid.map(str::to_string),
            ));
            if !is_error
                && let Some(change) = file_tool_change(&tool_name)
                && let Some(path) = file_path_for_tool(&tool_name, &tool_input)
            {
                events.push(Event::file_changed(
                    path,
                    change,
                    Evidence::Inferred,
                    tid.map(str::to_string),
                ));
            }
        }
    }

    fn handle_result(&mut self, obj: &Map<String, Value>, events: &mut Vec<Event>) {
        if let Some(cost) = as_number(obj.get("total_cost_usd")) {
            self.cost_usd = Some(cost);
        }
        if let Some(turns) = as_int(obj.get("num_turns")) {
            self.num_turns = Some(turns);
        }
        if let Some(reason) = non_empty_str(obj.get("stop_reason")) {
            self.stop_reason = Some(reason.to_string());
        }

        let mut usage_changed = false;
        if let Some(model_usage) =
            as_object(obj.get("modelUsage")).filter(|usage| !usage.is_empty())
        {
            let target = match &self.model {
                Some(model) if model_usage.contains_key(model) => model.clone(),
                _ => model_usage.keys().next().cloned().unwrap_or_default(),
            };
            if !target.is_empty() {
                self.record_model(Some(&Value::String(target.clone())));
                if let Some(stats) = as_object(model_usage.get(&target))
                    && let Some(cap) = as_int(stats.get("contextWindow"))
                    && cap > 0
                    && Some(cap) != self.context_window
                {
                    self.context_window = Some(cap);
                    usage_changed = true;
                }
            }
        }

        // On budget_exhausted, result.usage is all zeros while stream_event and modelUsage hold the totals.
        if let Some(raw_usage) = parse_usage(obj.get("usage"))
            && (raw_usage.base_input != 0
                || raw_usage.cache_write != 0
                || raw_usage.cache_read != 0
                || raw_usage.output != 0)
        {
            self.total_usage = Some(raw_usage);
            usage_changed = true;
        }

        if usage_changed {
            events.push(Event::usage_updated(self.snapshot_usage()));
        }

        let subtype = as_str(obj.get("subtype"));
        let is_error = is_truthy(obj.get("is_error")) || subtype != Some("success");
        if !is_error {
            if let Some(result) = as_str(obj.get("result")) {
                self.final_text = Some(result.to_string());
            }
            return;
        }

        let msg = error_message_from_result(obj);
        match subtype {
            Some("error_max_turns") => {
                let text = if msg.is_empty() {
                    "reached maximum turns".to_string()
                } else {
                    msg
                };
                self.error = Some(Diagnostic::new(ErrorCode::MaxTurns, text));
            }
            Some("error_max_budget_usd") => {
                let text = if msg.is_empty() {
                    "reached maximum budget".to_string()
                } else {
                    msg
                };
                self.error = Some(Diagnostic::new(ErrorCode::Budget, text));
            }
            _ => {
                let api_status = as_int(obj.get("api_error_status"));
                if let Some(code) = http_status_code(api_status) {
                    let text = if msg.is_empty() {
                        format!("API error {}", api_status.unwrap_or_default())
                    } else {
                        msg
                    };
                    self.error = Some(Diagnostic::new(code, text));
                } else if !msg.is_empty() {
                    self.error_text = msg;
                }
            }
        }
    }
}

impl Parser for ClaudeParser {
    fn feed_json(&mut self, obj: &Map<String, Value>) -> ParseResult<Vec<Event>> {
        let mut events = Vec::new();
        if let Some(session_id) = non_empty_str(obj.get("session_id"))
            && self.session_id.is_none()
        {
            self.session_id = Some(session_id.to_string());
            events.push(Event::session_identified(session_id));
        }
        match as_str(obj.get("type")) {
            Some("system") if as_str(obj.get("subtype")) == Some("init") => {
                self.record_model(obj.get("model"))
            }
            Some("stream_event") => {
                if let Some(inner) = as_object(obj.get("event")) {
                    self.handle_stream_event(inner, &mut events);
                }
            }
            Some("assistant") => self.handle_assistant(obj, &mut events),
            Some("user") => self.handle_user(obj, &mut events),
            Some("result") => self.handle_result(obj, &mut events),
            _ => {}
        }
        Ok(events)
    }

    fn feed_text(&mut self, _line: &str, _stream: Stream) -> ParseResult<Vec<Event>> {
        Ok(Vec::new())
    }

    fn finish(&mut self, _read_back: &ReadBack) -> ParseResult<Facts> {
        Ok(Facts {
            final_text: self.final_text.clone(),
            session_id: self
                .session_id
                .clone()
                .or_else(|| self.requested_session.clone()),
            model: self.model.clone(),
            usage: self.snapshot_usage(),
            cost_usd: self.cost_usd,
            num_turns: self.num_turns,
            stop_reason: self.stop_reason.clone(),
            error: self.error.clone(),
            error_text: self.error_text.clone(),
        })
    }
}

/// Runs `claude -p` with the prompt on stdin. The driver never adds a permission flag.
pub struct ClaudeDriver;

impl CliDriver for ClaudeDriver {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn executable(&self) -> &'static str {
        "claude"
    }

    fn launch(&self, req: &Request, exe: &Path, _tmp: &Path) -> Result<Launch, RequestError> {
        let checks = [
            reject_transport_flags(&req.args, &OWNED_FLAGS),
            reject_unsupported(req, &SUPPORTED),
            reject_conflicts(req, &PORTABLE_FLAGS),
        ];
        if let Some(check) = checks.into_iter().flatten().next() {
            return Err(check.into());
        }

        let mut argv: Vec<String> = vec![
            exe.to_string_lossy().into_owned(),
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
        ];
        if let Some(session_id) = req.session_id.as_deref().filter(|id| !id.is_empty()) {
            argv.extend(["--resume".to_string(), session_id.to_string()]);
        }
        if let Some(model) = &req.model {
            argv.extend(["--model".to_string(), model.clone()]);
        }
        if let Some(reasoning) = &req.reasoning {
            argv.extend(["--effort".to_string(), reasoning.clone()]);
        }
        if let Some(system_prompt) = &req.system_prompt {
            argv.extend(["--system-prompt".to_string(), system_prompt.clone()]);
        }
        argv.extend(req.args.iter().cloned());
        Ok(Launch {
            argv,
            stdin: Some(req.prompt.clone().into_bytes()),
            read_back: Vec::new(),
        })
    }

    fn parser(&self, req: &Request) -> ParseResult<Box<dyn Parser>> {
        Ok(Box::new(ClaudeParser::new(req.session_id.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::replay_usage_fixture;
    use crate::events::Event;
    use crate::types::Usage;

    /// Expected values come from the Python library `coding_agent_cli` 0.3.0: the parser replays
    /// `server/tests/fixtures/usage/claude.jsonl` line by line with `feed_json` or `feed_text`.
    #[test]
    fn the_usage_fixture_yields_the_python_events_and_facts() {
        let (events, facts) = replay_usage_fixture("claude", &mut ClaudeParser::new(None));
        let expected_events = vec![
            Event::session_identified("00000000-0000-0000-0000-000000000000"),
            Event::message_started(Some("msg_turn_1".to_string())),
            Event::usage_updated(Usage {
                input: Some(32241),
                output: Some(4),
                cache_read: Some(27855),
                cache_write: Some(100),
                context_used: Some(32245),
                context_window: None,
            }),
            Event::text_delta("Turn 1 reply", Some("msg_turn_1".to_string())),
            Event::usage_updated(Usage {
                input: Some(32241),
                output: Some(4),
                cache_read: Some(27855),
                cache_write: Some(100),
                context_used: Some(32245),
                context_window: None,
            }),
            Event::message_completed(Some("msg_turn_1".to_string())),
            Event::message_started(Some("msg_turn_2".to_string())),
            Event::usage_updated(Usage {
                input: Some(66291),
                output: Some(14),
                cache_read: Some(59855),
                cache_write: Some(150),
                context_used: Some(34060),
                context_window: None,
            }),
            Event::text_delta("Turn 2 reply", Some("msg_turn_2".to_string())),
            Event::usage_updated(Usage {
                input: Some(66291),
                output: Some(14),
                cache_read: Some(59855),
                cache_write: Some(150),
                context_used: Some(34060),
                context_window: None,
            }),
            Event::message_completed(Some("msg_turn_2".to_string())),
            Event::usage_updated(Usage {
                input: Some(66291),
                output: Some(14),
                cache_read: Some(59855),
                cache_write: Some(150),
                context_used: Some(34060),
                context_window: Some(200000),
            }),
        ];
        assert_eq!(events.len(), expected_events.len());
        for (index, (actual, expected)) in events.iter().zip(&expected_events).enumerate() {
            assert_eq!(actual, expected, "event {index}");
        }
        assert_eq!(
            facts,
            Facts {
                final_text: Some("Turn 1 reply\nTurn 2 reply".to_string()),
                session_id: Some("00000000-0000-0000-0000-000000000000".to_string()),
                model: Some("claude-opus-5-5".to_string()),
                usage: Usage {
                    input: Some(66291),
                    output: Some(14),
                    cache_read: Some(59855),
                    cache_write: Some(150),
                    context_used: Some(34060),
                    context_window: Some(200000)
                },
                cost_usd: None,
                num_turns: Some(2),
                stop_reason: Some("end_turn".to_string()),
                error: None,
                error_text: String::new(),
            }
        );
    }
}
