//! Port of `coding_agent_cli/_drivers/_common.py`: small conversion helpers shared by built-in drivers.
//!
//! The helpers read a JSON field that may be absent. They also hold the Python type checks that the
//! parsers use, such as `isinstance(value, str)`, so the parsers read like the Python code.

use serde_json::{Map, Value};

use crate::types::py_strip;

/// Convert a value to an integer like the Python `as_int`: an int is kept, a bool is not an int, a
/// string goes through `int()`, and anything else is `None`.
pub fn as_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => py_int(text),
        _ => None,
    }
}

/// Python `int(text)` for ASCII input: surrounding whitespace, a sign, and single underscores between
/// digits are accepted. A value outside `i64` gives `None`.
pub fn py_int(text: &str) -> Option<i64> {
    let trimmed = py_strip(text);
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let well_formed = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|ch| ch.is_ascii_digit() || ch == '_');
    if !well_formed {
        return None;
    }
    let cleaned: String = digits.chars().filter(|ch| *ch != '_').collect();
    let value: i64 = if negative {
        format!("-{cleaned}").parse().ok()?
    } else {
        cleaned.parse().ok()?
    };
    Some(value)
}

/// An integer that is not a bool and not a string: the Python `isinstance(value, int)` check.
pub fn plain_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

/// A number that is not a bool: the Python `isinstance(value, (int, float))` check.
pub fn as_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

/// A string: the Python `isinstance(value, str)` check.
pub fn as_str(value: Option<&Value>) -> Option<&str> {
    match value? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// A string that is not empty: `isinstance(value, str) and value`.
pub fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    as_str(value).filter(|text| !text.is_empty())
}

/// An object: the Python `isinstance(value, dict)` check.
pub fn as_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// An array: the Python `isinstance(value, list)` check.
pub fn as_array(value: Option<&Value>) -> Option<&Vec<Value>> {
    match value? {
        Value::Array(items) => Some(items),
        _ => None,
    }
}

/// The Python truth value of a JSON value. A missing key is `None`, which is false.
pub fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_none_or(|float| float != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
    }
}

/// A clone of the value, or `Null` for a missing key. Python `obj.get(key)` gives `None` there.
pub fn cloned_or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn as_int_follows_the_python_rules() {
        assert_eq!(as_int(Some(&json!(7))), Some(7));
        assert_eq!(as_int(Some(&json!(true))), None);
        assert_eq!(as_int(Some(&json!(1.0))), None);
        assert_eq!(as_int(Some(&json!(null))), None);
        assert_eq!(as_int(None), None);
        assert_eq!(as_int(Some(&json!(" 42 "))), Some(42));
        assert_eq!(as_int(Some(&json!("-3"))), Some(-3));
        assert_eq!(as_int(Some(&json!("+3"))), Some(3));
        assert_eq!(as_int(Some(&json!("1_000"))), Some(1000));
        assert_eq!(as_int(Some(&json!("1__0"))), None);
        assert_eq!(as_int(Some(&json!("_1"))), None);
        assert_eq!(as_int(Some(&json!("1.5"))), None);
        assert_eq!(as_int(Some(&json!(""))), None);
        assert_eq!(as_int(Some(&json!([1]))), None);
    }

    #[test]
    fn plain_int_rejects_strings_and_floats() {
        assert_eq!(plain_int(Some(&json!(5))), Some(5));
        assert_eq!(plain_int(Some(&json!("5"))), None);
        assert_eq!(plain_int(Some(&json!(false))), None);
        assert_eq!(plain_int(Some(&json!(5.5))), None);
    }

    #[test]
    fn truthiness_matches_python() {
        let truthy = [
            json!(true),
            json!(1),
            json!(-0.5),
            json!("x"),
            json!([0]),
            json!({"a": 1}),
        ];
        let falsy = [
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
            json!(null),
        ];
        assert!(truthy.iter().all(|value| is_truthy(Some(value))));
        assert!(falsy.iter().all(|value| !is_truthy(Some(value))));
        assert!(!is_truthy(None));
    }

    #[test]
    fn as_number_accepts_ints_and_floats_but_not_bools() {
        assert_eq!(as_number(Some(&json!(3))), Some(3.0));
        assert_eq!(as_number(Some(&json!(0.25))), Some(0.25));
        assert_eq!(as_number(Some(&json!(true))), None);
        assert_eq!(as_number(Some(&json!("1"))), None);
    }
}
