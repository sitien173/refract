//! Port of `coding_agent_cli/_drivers/pi.py`: the Pi CLI driver, which uses the non-interactive JSON
//! event stream of Pi.

use std::path::Path;

use serde_json::{Map, Value};

use super::common::{as_int, as_number, as_object, as_str, cloned_or_null, non_empty_str};
use crate::args::{reject_conflicts, reject_transport_flags, reject_unsupported};
use crate::classify::keyword_code;
use crate::driver::{CliDriver, Facts, Launch, ParseResult, Parser, ReadBack, RequestError};
use crate::events::{Activity, Event, Stream, ToolStatus};
use crate::types::{Diagnostic, ErrorCode, Request, Usage, py_strip};

const OWNED_FLAGS: [&str; 4] = ["--mode", "--session", "-p", "--print"];
const PORTABLE_FLAGS: [(&str, &[&str]); 3] = [
    ("model", &["--model"]),
    ("reasoning", &["--thinking"]),
    ("system_prompt", &["--system-prompt"]),
];
const SUPPORTED: [&str; 3] = ["model", "reasoning", "system_prompt"];

fn add_opt(total: Option<i64>, value: Option<i64>) -> Option<i64> {
    match value {
        None => total,
        Some(value) => Some(total.unwrap_or(0) + value),
    }
}

/// Parse the JSONL stream of `pi --mode json` into events and facts.
#[derive(Default)]
pub struct PiParser {
    session_id: Option<String>,
    model: Option<String>,
    message_open: bool,
    message_id: Option<String>,
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    context_used: Option<i64>,
    cost_usd: Option<f64>,
    num_turns: i64,
    stop_reason: Option<String>,
    error: Option<Diagnostic>,
    error_lines: Vec<String>,
}

impl PiParser {
    pub fn new() -> Self {
        PiParser::default()
    }

    fn record_model(&mut self, model: Option<&Value>) {
        if let Some(model) = non_empty_str(model) {
            self.model = Some(model.to_string());
        }
    }

    fn usage(&self) -> Usage {
        Usage {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            context_used: self.context_used,
            context_window: None,
        }
    }

    fn handle_message_end(&mut self, msg: &Map<String, Value>) -> Vec<Event> {
        let mut events = Vec::new();
        self.record_model(msg.get("model"));
        let stop_reason = as_str(msg.get("stopReason"));
        if let Some(reason) = stop_reason.filter(|reason| !reason.is_empty()) {
            self.stop_reason = Some(reason.to_string());
        }

        // The optional errorMessage of an assistant message carries the failure text.
        let err_msg = non_empty_str(msg.get("errorMessage"));
        if stop_reason == Some("error") || err_msg.is_some() {
            let text = err_msg.unwrap_or("assistant message failed");
            let code = keyword_code(text).unwrap_or(ErrorCode::ExecutionError);
            self.error = Some(Diagnostic::new(code, text));
        } else if matches!(stop_reason, Some("stop" | "toolUse")) {
            // Only a confirmed successful assistant message clears an earlier transient error.
            self.error = None;
        }

        if let Some(usage) = as_object(msg.get("usage")) {
            let raw_input = as_int(usage.get("input"));
            let out = as_int(usage.get("output"));
            let cache_read = as_int(usage.get("cacheRead"));
            let cache_write = as_int(usage.get("cacheWrite"));
            if raw_input.is_some() || out.is_some() || cache_read.is_some() || cache_write.is_some()
            {
                // Pi reports uncached input separately from cacheRead and cacheWrite.
                let turn_input =
                    raw_input.map(|raw| raw + cache_read.unwrap_or(0) + cache_write.unwrap_or(0));
                self.input = add_opt(self.input, turn_input);
                self.output = add_opt(self.output, out);
                self.cache_read = add_opt(self.cache_read, cache_read);
                self.cache_write = add_opt(self.cache_write, cache_write);
                if let Some(turn_input) = turn_input {
                    self.context_used = Some(turn_input + out.unwrap_or(0));
                }
                events.push(Event::usage_updated(self.usage()));
            }
            if let Some(cost) = as_object(usage.get("cost"))
                && let Some(total) = as_number(cost.get("total"))
            {
                self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + total);
            }
        }

        if self.message_open {
            self.message_open = false;
            events.push(Event::message_completed(self.message_id.take()));
        }
        events
    }
}

fn tool_entity(obj: &Map<String, Value>) -> (String, Option<String>) {
    let tool_name = as_str(obj.get("toolName")).unwrap_or("").to_string();
    let entity_id = non_empty_str(obj.get("toolCallId")).map(str::to_string);
    (tool_name, entity_id)
}

impl Parser for PiParser {
    fn feed_json(&mut self, obj: &Map<String, Value>) -> ParseResult<Vec<Event>> {
        let events = match as_str(obj.get("type")) {
            Some("session") => match non_empty_str(obj.get("id")) {
                Some(id) if self.session_id.as_deref() != Some(id) => {
                    self.session_id = Some(id.to_string());
                    vec![Event::session_identified(id)]
                }
                _ => Vec::new(),
            },
            Some("message_start") => match as_object(obj.get("message")) {
                Some(msg) if as_str(msg.get("role")) == Some("assistant") => {
                    self.record_model(msg.get("model"));
                    self.message_open = true;
                    self.message_id = non_empty_str(msg.get("responseId")).map(str::to_string);
                    vec![Event::message_started(self.message_id.clone())]
                }
                _ => Vec::new(),
            },
            Some("message_update") => {
                let Some(update) = as_object(obj.get("assistantMessageEvent")) else {
                    return Ok(Vec::new());
                };
                let Some(delta) = non_empty_str(update.get("delta")) else {
                    return Ok(Vec::new());
                };
                match as_str(update.get("type")) {
                    Some("text_delta") => vec![Event::text_delta(delta, self.message_id.clone())],
                    Some("thinking_delta") => {
                        vec![Event::reasoning_delta(delta, self.message_id.clone())]
                    }
                    _ => Vec::new(),
                }
            }
            Some("message_end") => match as_object(obj.get("message")) {
                Some(msg) if as_str(msg.get("role")) == Some("assistant") => {
                    self.handle_message_end(msg)
                }
                _ => Vec::new(),
            },
            Some("tool_execution_start") => {
                let (tool_name, entity_id) = tool_entity(obj);
                let activity = if tool_name == "bash" {
                    Activity::Command
                } else {
                    Activity::ToolCall
                };
                vec![Event::tool_started(
                    tool_name,
                    activity,
                    cloned_or_null(obj.get("args")),
                    entity_id,
                )]
            }
            Some("tool_execution_end") => {
                let (tool_name, entity_id) = tool_entity(obj);
                let status = match obj.get("isError") {
                    Some(Value::Bool(true)) => ToolStatus::Error,
                    Some(Value::Bool(false)) => ToolStatus::Completed,
                    _ => ToolStatus::Unknown,
                };
                vec![Event::tool_completed(
                    tool_name,
                    status,
                    cloned_or_null(obj.get("result")),
                    entity_id,
                )]
            }
            Some("turn_end") => {
                self.num_turns += 1;
                Vec::new()
            }
            _ => Vec::new(),
        };
        Ok(events)
    }

    fn feed_text(&mut self, line: &str, _stream: Stream) -> ParseResult<Vec<Event>> {
        let stripped = py_strip(line);
        if !stripped.is_empty() {
            self.error_lines.push(stripped.to_string());
        }
        Ok(Vec::new())
    }

    fn finish(&mut self, _read_back: &ReadBack) -> ParseResult<Facts> {
        Ok(Facts {
            session_id: self.session_id.clone(),
            model: self.model.clone(),
            usage: self.usage(),
            cost_usd: self.cost_usd,
            num_turns: (self.num_turns != 0).then_some(self.num_turns),
            stop_reason: self.stop_reason.clone(),
            error: self.error.clone(),
            error_text: self.error_lines.join("\n"),
            ..Facts::default()
        })
    }
}

/// Runs `pi --mode json` with the prompt on stdin. It never adds an approval flag.
pub struct PiDriver;

impl CliDriver for PiDriver {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn executable(&self) -> &'static str {
        "pi"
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
            "--mode".into(),
            "json".into(),
        ];
        if let Some(session_id) = req.session_id.as_deref().filter(|id| !id.is_empty()) {
            argv.extend(["--session".to_string(), session_id.to_string()]);
        }
        if let Some(model) = &req.model {
            argv.extend(["--model".to_string(), model.clone()]);
        }
        if let Some(reasoning) = &req.reasoning {
            argv.extend(["--thinking".to_string(), reasoning.clone()]);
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

    fn parser(&self, _req: &Request) -> ParseResult<Box<dyn Parser>> {
        Ok(Box::new(PiParser::new()))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::drivers::replay_usage_fixture;
    use crate::events::{Activity, Event, ToolStatus};
    use crate::types::Usage;

    const BIG_TEXT_1: &str = "---\nname: using-refract\ndescription: \"Use at the start of every conversation, before the first reply, clarifying question, or tool call. Matches the request to the skills that apply and decides whether the work is direct or coordinated.\"\n---\n\n# Using Refract\n\n## Role\n\nYou route every request to its skills before acting. This file is also the\nsingle source of truth for coordination scope.\n\n## Precedence\n\n1. User instructions: direct requests, CLAUDE.md, AGENTS.md, GEMINI.md.\n2. Skills.\n3. Default behavior.\n\nSkip a skill workflow only when the user explicitly says to.\n\n## Workflow\n\n1. **Match.** Before any response, clarifying question, file read, or command,\n   scan the available skills. Invoke each skill whose description matches the\n   request, and every skill the user names.\n2. **Order.** Process skills run first and set the approach. Implementation\n   skills carry it out.\n   - \"Let's build X\" → `brainstorming`, then implementation skills.\n   - \"Fix this bug\" → `systematic-debugging`, then domain skills.\n   - Before plan mode on coordinated work, run `brainstorming` unless a\n     confirmed design already exists.\n3. **Announce.** Say \"Using <skill> to <purpose>.\"\n4. **Classify scope** with the rule below and emit the scope line.\n5. **Follow** the skill exactly. If on reading it does not fit, state why in\n   one line and drop it.\n\n## Scope Decision\n\nEmit one line before acting:\n\n```text\nScope: direct | coordinated - <deciding signal>\n```\n\nThe work is **coordinated** when any risk signal is present, whatever its size:\n\n- it spans multiple phases or components,\n- it carries real correctness, security, data-loss, or migration risk,\n- it needs a design decision,\n- the user asks for a plan.\n\nOtherwise it is **direct**. Typical direct work:\n\n- a single-file or trivially scoped edit,\n- documentation, comments, config, or formatting,\n- a rename, string change, dependency bump, or one-line fix,\n- anything the user asks you to just do directly.\n\nA risk signal outranks these examples. A one-line auth check or a major-version\nbump is coordinated. When the signal is genuinely ambiguous, ask one bounded\nquestion: direct or planned.\n\nDirect work uses your own tools and skips all three gates. Process skills such\nas `systematic-debugging`, `test-driven-development`, and\n`verifying-before-completion` still apply. Coordinated work loads\n`coordinating-multi-model-work`.\n";

    /// Expected values come from the Python library `coding_agent_cli` 0.3.0: the parser replays
    /// `server/tests/fixtures/usage/pi.jsonl` line by line with `feed_json` or `feed_text`.
    #[test]
    fn the_usage_fixture_yields_the_python_events_and_facts() {
        let (events, facts) = replay_usage_fixture("pi", &mut PiParser::new());
        let expected_events = vec![
            Event::session_identified("00000000-0000-0000-0000-000000000000"),
            Event::message_started(None),
            Event::usage_updated(Usage { input: Some(12016), output: Some(42), cache_read: Some(0), cache_write: Some(0), context_used: Some(12058), context_window: None }),
            Event::message_completed(None),
            Event::tool_started("read", Activity::ToolCall, json!({ "path": "/home/user/projects/refract/plugin/skills/using-refract/SKILL.md", "offset": null, "limit": null }), Some("call_d4990e35d0114cadae78314fbc63b62a|fc_0acd20e9373b0da9016ad8d58c16d48191afbd46341425b83b".to_string())),
            Event::tool_completed("read", ToolStatus::Completed, json!({ "content": [{ "type": "text", "text": BIG_TEXT_1 }], "structuredContent": BIG_TEXT_1 }), Some("call_d4990e35d0114cadae78314fbc63b62a|fc_0acd20e9373b0da9016ad8d58c16d48191afbd46341425b83b".to_string())),
            Event::message_started(None),
            Event::text_delta("OK", None),
            Event::usage_updated(Usage { input: Some(24638), output: Some(47), cache_read: Some(11904), cache_write: Some(0), context_used: Some(12627), context_window: None }),
            Event::message_completed(None),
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
                model: Some("gpt-6.1-sol".to_string()),
                usage: Usage {
                    input: Some(24638),
                    output: Some(47),
                    cache_read: Some(11904),
                    cache_write: Some(0),
                    context_used: Some(12627),
                    context_window: None
                },
                cost_usd: Some(0.027128399999999997),
                num_turns: Some(2),
                stop_reason: Some("stop".to_string()),
                error: None,
                error_text: String::new(),
            }
        );
    }
}
