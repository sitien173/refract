//! Port of `coding_agent_cli/events.py`: typed run events. Consumers must ignore kinds they do not know.

use serde_json::{Map, Value, json};

use crate::types::{Diagnostic, RunResult, Usage};

/// The event schema version.
pub const SCHEMA_VERSION: u32 = 2;

/// A JSON value. `Value::Null` stands for the Python `None`.
pub type JsonValue = Value;

/// Which pipe a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    pub fn as_str(self) -> &'static str {
        match self {
            Stream::Stdout => "stdout",
            Stream::Stderr => "stderr",
        }
    }
}

/// The kind of work a tool event reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Command,
    ToolCall,
}

impl Activity {
    pub fn as_str(self) -> &'static str {
        match self {
            Activity::Command => "command",
            Activity::ToolCall => "tool_call",
        }
    }
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Completed,
    Error,
    Unknown,
}

impl ToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolStatus::Completed => "completed",
            ToolStatus::Error => "error",
            ToolStatus::Unknown => "unknown",
        }
    }
}

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
    Unknown,
}

impl FileChange {
    pub fn as_str(self) -> &'static str {
        match self {
            FileChange::Added => "added",
            FileChange::Modified => "modified",
            FileChange::Deleted => "deleted",
            FileChange::Unknown => "unknown",
        }
    }
}

/// Whether the CLI reported a file change or the driver inferred it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    Reported,
    Inferred,
}

impl Evidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Evidence::Reported => "reported",
            Evidence::Inferred => "inferred",
        }
    }
}

/// One typed event. Each variant ports one class of `events.py`.
///
/// `sequence` is 0 until the driver numbers the event. `entity_id` ties related events together.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    SessionIdentified {
        session_id: String,
        sequence: u64,
        entity_id: Option<String>,
    },
    MessageStarted {
        sequence: u64,
        entity_id: Option<String>,
    },
    TextDelta {
        text: String,
        sequence: u64,
        entity_id: Option<String>,
    },
    ReasoningDelta {
        text: String,
        sequence: u64,
        entity_id: Option<String>,
    },
    MessageCompleted {
        sequence: u64,
        entity_id: Option<String>,
    },
    ToolStarted {
        tool: String,
        activity: Activity,
        input: JsonValue,
        sequence: u64,
        entity_id: Option<String>,
    },
    ToolCompleted {
        tool: String,
        status: ToolStatus,
        output: JsonValue,
        sequence: u64,
        entity_id: Option<String>,
    },
    FileChanged {
        path: String,
        change: FileChange,
        evidence: Evidence,
        sequence: u64,
        entity_id: Option<String>,
    },
    Notice {
        code: String,
        message: String,
        sequence: u64,
        entity_id: Option<String>,
    },
    /// A full replacement snapshot of usage so far, not an increment.
    UsageUpdated {
        usage: Usage,
        sequence: u64,
        entity_id: Option<String>,
    },
    RawEvent {
        stream: Stream,
        data: Map<String, Value>,
        sequence: u64,
        entity_id: Option<String>,
    },
    RunCompleted {
        result: Box<RunResult>,
        sequence: u64,
        entity_id: Option<String>,
    },
}

impl Event {
    pub fn session_identified(session_id: impl Into<String>) -> Event {
        Event::SessionIdentified {
            session_id: session_id.into(),
            sequence: 0,
            entity_id: None,
        }
    }

    pub fn message_started(entity_id: Option<String>) -> Event {
        Event::MessageStarted {
            sequence: 0,
            entity_id,
        }
    }

    pub fn text_delta(text: impl Into<String>, entity_id: Option<String>) -> Event {
        Event::TextDelta {
            text: text.into(),
            sequence: 0,
            entity_id,
        }
    }

    pub fn reasoning_delta(text: impl Into<String>, entity_id: Option<String>) -> Event {
        Event::ReasoningDelta {
            text: text.into(),
            sequence: 0,
            entity_id,
        }
    }

    pub fn message_completed(entity_id: Option<String>) -> Event {
        Event::MessageCompleted {
            sequence: 0,
            entity_id,
        }
    }

    pub fn tool_started(
        tool: impl Into<String>,
        activity: Activity,
        input: JsonValue,
        entity_id: Option<String>,
    ) -> Event {
        Event::ToolStarted {
            tool: tool.into(),
            activity,
            input,
            sequence: 0,
            entity_id,
        }
    }

    pub fn tool_completed(
        tool: impl Into<String>,
        status: ToolStatus,
        output: JsonValue,
        entity_id: Option<String>,
    ) -> Event {
        Event::ToolCompleted {
            tool: tool.into(),
            status,
            output,
            sequence: 0,
            entity_id,
        }
    }

    pub fn file_changed(
        path: impl Into<String>,
        change: FileChange,
        evidence: Evidence,
        entity_id: Option<String>,
    ) -> Event {
        Event::FileChanged {
            path: path.into(),
            change,
            evidence,
            sequence: 0,
            entity_id,
        }
    }

    pub fn notice(
        code: impl Into<String>,
        message: impl Into<String>,
        entity_id: Option<String>,
    ) -> Event {
        Event::Notice {
            code: code.into(),
            message: message.into(),
            sequence: 0,
            entity_id,
        }
    }

    pub fn usage_updated(usage: Usage) -> Event {
        Event::UsageUpdated {
            usage,
            sequence: 0,
            entity_id: None,
        }
    }

    pub fn raw(stream: Stream, data: Map<String, Value>) -> Event {
        Event::RawEvent {
            stream,
            data,
            sequence: 0,
            entity_id: None,
        }
    }

    pub fn run_completed(result: RunResult, sequence: u64) -> Event {
        Event::RunCompleted {
            result: Box::new(result),
            sequence,
            entity_id: None,
        }
    }

    /// The wire kind, for example `"assistant.text.delta"`.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::SessionIdentified { .. } => "session.identified",
            Event::MessageStarted { .. } => "assistant.message.started",
            Event::TextDelta { .. } => "assistant.text.delta",
            Event::ReasoningDelta { .. } => "assistant.reasoning.delta",
            Event::MessageCompleted { .. } => "assistant.message.completed",
            Event::ToolStarted { .. } => "tool.started",
            Event::ToolCompleted { .. } => "tool.completed",
            Event::FileChanged { .. } => "file.changed",
            Event::Notice { .. } => "notice",
            Event::UsageUpdated { .. } => "usage.updated",
            Event::RawEvent { .. } => "raw",
            Event::RunCompleted { .. } => "run.completed",
        }
    }

    pub fn sequence(&self) -> u64 {
        match self {
            Event::SessionIdentified { sequence, .. }
            | Event::MessageStarted { sequence, .. }
            | Event::TextDelta { sequence, .. }
            | Event::ReasoningDelta { sequence, .. }
            | Event::MessageCompleted { sequence, .. }
            | Event::ToolStarted { sequence, .. }
            | Event::ToolCompleted { sequence, .. }
            | Event::FileChanged { sequence, .. }
            | Event::Notice { sequence, .. }
            | Event::UsageUpdated { sequence, .. }
            | Event::RawEvent { sequence, .. }
            | Event::RunCompleted { sequence, .. } => *sequence,
        }
    }

    /// Return the event with its sequence number replaced.
    pub fn with_sequence(mut self, value: u64) -> Event {
        match &mut self {
            Event::SessionIdentified { sequence, .. }
            | Event::MessageStarted { sequence, .. }
            | Event::TextDelta { sequence, .. }
            | Event::ReasoningDelta { sequence, .. }
            | Event::MessageCompleted { sequence, .. }
            | Event::ToolStarted { sequence, .. }
            | Event::ToolCompleted { sequence, .. }
            | Event::FileChanged { sequence, .. }
            | Event::Notice { sequence, .. }
            | Event::UsageUpdated { sequence, .. }
            | Event::RawEvent { sequence, .. }
            | Event::RunCompleted { sequence, .. } => *sequence = value,
        }
        self
    }

    pub fn entity_id(&self) -> Option<&str> {
        match self {
            Event::SessionIdentified { entity_id, .. }
            | Event::MessageStarted { entity_id, .. }
            | Event::TextDelta { entity_id, .. }
            | Event::ReasoningDelta { entity_id, .. }
            | Event::MessageCompleted { entity_id, .. }
            | Event::ToolStarted { entity_id, .. }
            | Event::ToolCompleted { entity_id, .. }
            | Event::FileChanged { entity_id, .. }
            | Event::Notice { entity_id, .. }
            | Event::UsageUpdated { entity_id, .. }
            | Event::RawEvent { entity_id, .. }
            | Event::RunCompleted { entity_id, .. } => entity_id.as_deref(),
        }
    }

    /// The event as a JSON object: `kind`, `sequence`, `entity_id`, and the fields of the Python class.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("kind".into(), json!(self.kind()));
        object.insert("sequence".into(), json!(self.sequence()));
        object.insert("entity_id".into(), json!(self.entity_id()));
        match self {
            Event::SessionIdentified { session_id, .. } => {
                object.insert("session_id".into(), json!(session_id));
            }
            Event::MessageStarted { .. } | Event::MessageCompleted { .. } => {}
            Event::TextDelta { text, .. } | Event::ReasoningDelta { text, .. } => {
                object.insert("text".into(), json!(text));
            }
            Event::ToolStarted {
                tool,
                activity,
                input,
                ..
            } => {
                object.insert("tool".into(), json!(tool));
                object.insert("activity".into(), json!(activity.as_str()));
                object.insert("input".into(), input.clone());
            }
            Event::ToolCompleted {
                tool,
                status,
                output,
                ..
            } => {
                object.insert("tool".into(), json!(tool));
                object.insert("status".into(), json!(status.as_str()));
                object.insert("output".into(), output.clone());
            }
            Event::FileChanged {
                path,
                change,
                evidence,
                ..
            } => {
                object.insert("path".into(), json!(path));
                object.insert("change".into(), json!(change.as_str()));
                object.insert("evidence".into(), json!(evidence.as_str()));
            }
            Event::Notice { code, message, .. } => {
                object.insert("code".into(), json!(code));
                object.insert("message".into(), json!(message));
            }
            Event::UsageUpdated { usage, .. } => {
                object.insert("usage".into(), usage_json(usage));
            }
            Event::RawEvent { stream, data, .. } => {
                object.insert("stream".into(), json!(stream.as_str()));
                object.insert("data".into(), Value::Object(data.clone()));
            }
            Event::RunCompleted { result, .. } => {
                object.insert("result".into(), result_json(result));
            }
        }
        Value::Object(object)
    }
}

/// A usage snapshot as a JSON object with the six fields of the Python class.
pub fn usage_json(usage: &Usage) -> Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "cache_read": usage.cache_read,
        "cache_write": usage.cache_write,
        "context_used": usage.context_used,
        "context_window": usage.context_window,
    })
}

fn diagnostic_json(diagnostic: &Diagnostic) -> Value {
    json!({"code": diagnostic.code.as_str(), "message": diagnostic.message})
}

/// A result as a JSON object with the fields of the Python class.
pub fn result_json(result: &RunResult) -> Value {
    json!({
        "outcome": result.outcome.as_str(),
        "text": result.text,
        "session_id": result.session_id,
        "model": result.model,
        "usage": usage_json(&result.usage),
        "cost_usd": result.cost_usd,
        "duration_s": result.duration_s,
        "num_turns": result.num_turns,
        "stop_reason": result.stop_reason,
        "returncode": result.returncode,
        "error": result.error.as_ref().map(diagnostic_json),
        "warnings": result.warnings.iter().map(diagnostic_json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Outcome;

    #[test]
    fn kinds_match_the_python_classes() {
        let kinds = [
            Event::session_identified("s").kind(),
            Event::message_started(None).kind(),
            Event::text_delta("t", None).kind(),
            Event::reasoning_delta("t", None).kind(),
            Event::message_completed(None).kind(),
            Event::tool_started("t", Activity::Command, Value::Null, None).kind(),
            Event::tool_completed("t", ToolStatus::Unknown, Value::Null, None).kind(),
            Event::file_changed("p", FileChange::Added, Evidence::Reported, None).kind(),
            Event::notice("c", "m", None).kind(),
            Event::usage_updated(Usage::default()).kind(),
            Event::raw(Stream::Stdout, Map::new()).kind(),
            Event::run_completed(RunResult::new(Outcome::Success), 1).kind(),
        ];
        assert_eq!(
            kinds,
            [
                "session.identified",
                "assistant.message.started",
                "assistant.text.delta",
                "assistant.reasoning.delta",
                "assistant.message.completed",
                "tool.started",
                "tool.completed",
                "file.changed",
                "notice",
                "usage.updated",
                "raw",
                "run.completed",
            ]
        );
        assert_eq!(SCHEMA_VERSION, 2);
    }

    #[test]
    fn sequence_and_entity_id_are_readable_and_replaceable() {
        let event = Event::text_delta("hi", Some("m1".into())).with_sequence(7);
        assert_eq!((event.sequence(), event.entity_id()), (7, Some("m1")));
        let json = event.to_json();
        assert_eq!(json["kind"], "assistant.text.delta");
        assert_eq!(json["sequence"], 7);
        assert_eq!(json["entity_id"], "m1");
        assert_eq!(json["text"], "hi");
    }

    #[test]
    fn usage_json_keeps_unknown_values_as_null() {
        let usage = Usage {
            input: Some(3),
            ..Usage::default()
        };
        let value = usage_json(&usage);
        assert_eq!(value["input"], 3);
        assert!(value["output"].is_null());
    }
}
