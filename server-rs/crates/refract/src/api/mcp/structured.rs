//! The structured output of the tools `list` and `wait`.
//!
//! The text result of each of these tools also travels as `structuredContent`. The output schema of each is in the
//! tool list. `server/tests/test_mcp_schema_contract.py` checks the served payloads against those schemas.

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
}
