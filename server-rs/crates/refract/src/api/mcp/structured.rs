//! Port of `server/src/refract/api/mcp/structured.py`: the structured output of the tools `list` and `wait`.
//!
//! Python wraps each of these tools so that its text result also travels as `structuredContent`. The output schema of
//! each is in the tool list. The two structs here name the fields that the schema requires, and a test checks that
//! each rendered payload matches them.

use serde::Deserialize;
use serde_json::{Map, Value};

/// The tools whose result also carries `structuredContent`.
pub const STRUCTURED_TOOLS: [&str; 2] = ["list", "wait"];

/// True when `name` is a tool with structured output.
pub fn is_structured(name: &str) -> bool {
    STRUCTURED_TOOLS.contains(&name)
}

/// The structured copy of the text result: the parsed JSON object, or None when the text is not an object.
pub fn structured_result(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// The output of `list`.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct ListOutput {
    pub active: Vec<Map<String, Value>>,
    pub recent: Vec<Map<String, Value>>,
    pub agents: Vec<String>,
    pub profiles: Map<String, Value>,
}

/// The output of `wait`.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct WaitOutput {
    pub job: Map<String, Value>,
    pub result: String,
    pub truncated: bool,
    pub result_path: Option<String>,
    pub pending_question: Option<Map<String, Value>>,
    pub failure_kind: Option<String>,
    pub error: Option<String>,
    pub next_target: Option<String>,
    pub model: Option<String>,
    pub duration_ms: Option<i64>,
    pub tokens: Map<String, Value>,
    pub steps: Value,
    pub attempts: Vec<Map<String, Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_list_and_wait_are_structured() {
        assert!(is_structured("list") && is_structured("wait"));
        assert!(!is_structured("submit") && !is_structured("board_read"));
    }

    #[test]
    fn the_structured_copy_is_the_parsed_text() {
        let copy = structured_result(r#"{"a":[1,2],"b":null}"#).unwrap();
        assert_eq!(
            Value::Object(copy),
            serde_json::json!({"a": [1, 2], "b": null})
        );
        assert!(structured_result("[1]").is_none());
        assert!(structured_result("nope").is_none());
    }

    #[test]
    fn the_output_structs_accept_a_rendered_payload() {
        let wait = r#"{"job":{},"result":"","truncated":false,"result_path":null,"pending_question":null,"failure_kind":null,"error":null,"next_target":null,"model":null,"duration_ms":null,"tokens":{},"steps":null,"attempts":[]}"#;
        serde_json::from_str::<WaitOutput>(wait).unwrap();
        let list = r#"{"active":[],"recent":[],"agents":["advise"],"profiles":{"default":"x","available":[],"issues":[]}}"#;
        serde_json::from_str::<ListOutput>(list).unwrap();
    }
}
