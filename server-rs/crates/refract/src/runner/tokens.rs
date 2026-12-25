//! Port of `server/src/refract/runner/tokens.py`: flat token counters, six nullable integers. A value is null when
//! unknown and is never zero-filled.

use refract_agent_cli::types::Usage;
use serde_json::{Map, Value, json};

/// The keys of a token snapshot, in the order of the Python tuple.
pub const TOKEN_KEYS: [&str; 6] = [
    "context_used",
    "context_window",
    "input",
    "output",
    "cache_read",
    "cache_write",
];

/// The keys that report consumption, not context.
pub const CONSUMPTION_KEYS: [&str; 4] = ["input", "output", "cache_read", "cache_write"];

/// A count is a non-negative integer. A boolean, a float, a string, or a negative number is unknown.
pub fn count_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().filter(|count| *count >= 0),
        _ => None,
    }
}

/// The Python `dict[str, int | None]` of one attempt: each field is a count or unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenSnapshot {
    pub context_used: Option<i64>,
    pub context_window: Option<i64>,
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
}

impl TokenSnapshot {
    /// The field of a key in `TOKEN_KEYS`. An unknown key is unknown.
    pub fn get(&self, key: &str) -> Option<i64> {
        match key {
            "context_used" => self.context_used,
            "context_window" => self.context_window,
            "input" => self.input,
            "output" => self.output,
            "cache_read" => self.cache_read,
            "cache_write" => self.cache_write,
            _ => None,
        }
    }

    /// The snapshot as a JSON object with the six keys in the order of `TOKEN_KEYS`.
    pub fn to_json(&self) -> Value {
        json!({
            "context_used": self.context_used,
            "context_window": self.context_window,
            "input": self.input,
            "output": self.output,
            "cache_read": self.cache_read,
            "cache_write": self.cache_write,
        })
    }
}

impl From<&Usage> for TokenSnapshot {
    fn from(usage: &Usage) -> Self {
        TokenSnapshot {
            context_used: usage.context_used,
            context_window: usage.context_window,
            input: usage.input,
            output: usage.output,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
        }
    }
}

fn known(value: Option<i64>) -> Option<i64> {
    value.filter(|count| *count >= 0)
}

/// Backend totals and context are recorded per field. An unrecorded field stays unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenCounters {
    snapshot: TokenSnapshot,
}

impl TokenCounters {
    pub fn new() -> Self {
        TokenCounters::default()
    }

    /// Record each total that is a count. A value that is not a count leaves the earlier total as it is.
    pub fn record_totals(
        &mut self,
        input: Option<i64>,
        output: Option<i64>,
        cache_read: Option<i64>,
        cache_write: Option<i64>,
    ) {
        let totals = [
            (&mut self.snapshot.input, input),
            (&mut self.snapshot.output, output),
            (&mut self.snapshot.cache_read, cache_read),
            (&mut self.snapshot.cache_write, cache_write),
        ];
        for (slot, value) in totals {
            if let Some(count) = known(value) {
                *slot = Some(count);
            }
        }
    }

    /// Record the context size that is a count. A value that is not a count leaves the earlier size as it is.
    pub fn record_context(&mut self, used: Option<i64>, window: Option<i64>) {
        if let Some(count) = known(used) {
            self.snapshot.context_used = Some(count);
        }
        if let Some(count) = known(window) {
            self.snapshot.context_window = Some(count);
        }
    }

    /// Build the counters from a snapshot. A field that is unknown in the snapshot stays unknown.
    pub fn from_snapshot(snapshot: &TokenSnapshot) -> Self {
        let mut counters = TokenCounters::new();
        counters.record_totals(
            snapshot.input,
            snapshot.output,
            snapshot.cache_read,
            snapshot.cache_write,
        );
        counters.record_context(snapshot.context_used, snapshot.context_window);
        counters
    }

    /// The Python `as_dict`.
    pub fn as_snapshot(&self) -> TokenSnapshot {
        self.snapshot
    }
}

/// Build one attempt's counters from a snapshot. A key absent from the snapshot is unknown.
pub fn counters_from(values: &Map<String, Value>) -> TokenCounters {
    let count = |key: &str| values.get(key).and_then(count_of);
    let mut counters = TokenCounters::new();
    counters.record_totals(
        count("input"),
        count("output"),
        count("cache_read"),
        count("cache_write"),
    );
    counters.record_context(count("context_used"), count("context_window"));
    counters
}

/// One attempt's tokens. Context used is unknown if unreported and is capped at the window.
pub fn attempt_tokens(counters: Option<&TokenCounters>) -> Option<TokenSnapshot> {
    let mut tokens = counters?.as_snapshot();
    if let (Some(used), Some(window)) = (tokens.context_used, tokens.context_window) {
        tokens.context_used = Some(used.min(window));
    }
    Some(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    #[test]
    fn counters_start_with_every_field_unknown() {
        assert_eq!(TokenCounters::new().as_snapshot(), TokenSnapshot::default());
        let json = TokenCounters::new().as_snapshot().to_json();
        for key in TOKEN_KEYS {
            assert!(json[key].is_null(), "{key}");
        }
    }

    #[test]
    fn a_snapshot_lists_the_keys_in_the_python_order() {
        let keys: Vec<String> = TokenSnapshot::default()
            .to_json()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, TOKEN_KEYS);
        assert_eq!(
            CONSUMPTION_KEYS,
            ["input", "output", "cache_read", "cache_write"]
        );
    }

    #[test]
    fn only_a_non_negative_integer_is_a_count() {
        use serde_json::json;
        assert_eq!(count_of(&json!(0)), Some(0));
        assert_eq!(count_of(&json!(17)), Some(17));
        for rejected in [
            json!(-1),
            json!(1.5),
            json!(3.0),
            json!(true),
            json!("4"),
            json!(null),
            json!([1]),
        ] {
            assert_eq!(count_of(&rejected), None, "{rejected}");
        }
    }

    #[test]
    fn counters_from_a_snapshot_keep_the_known_fields_only() {
        let counters = counters_from(&object(json!({
            "input": 3, "output": 4, "cache_read": null, "cache_write": -2, "context_used": 7,
            "context_window": true, "unrelated": 9,
        })));
        assert_eq!(
            counters.as_snapshot(),
            TokenSnapshot {
                input: Some(3),
                output: Some(4),
                context_used: Some(7),
                ..TokenSnapshot::default()
            }
        );
    }

    #[test]
    fn a_later_record_replaces_a_total_and_an_unknown_value_keeps_it() {
        let mut counters = TokenCounters::new();
        counters.record_totals(Some(5), None, Some(0), None);
        counters.record_totals(Some(9), Some(-1), None, None);
        counters.record_context(Some(10), Some(100));
        counters.record_context(None, Some(-5));
        assert_eq!(
            counters.as_snapshot(),
            TokenSnapshot {
                context_used: Some(10),
                context_window: Some(100),
                input: Some(9),
                output: None,
                cache_read: Some(0),
                cache_write: None,
            }
        );
    }

    #[test]
    fn counters_round_trip_through_a_snapshot() {
        let snapshot = TokenSnapshot {
            input: Some(1),
            cache_write: Some(2),
            context_window: Some(3),
            ..TokenSnapshot::default()
        };
        assert_eq!(
            TokenCounters::from_snapshot(&snapshot).as_snapshot(),
            snapshot
        );
    }

    #[test]
    fn attempt_tokens_are_absent_without_counters() {
        assert_eq!(attempt_tokens(None), None);
    }

    #[test]
    fn attempt_tokens_cap_the_context_used_at_the_window() {
        let counters = counters_from(&object(json!({"context_used": 500, "context_window": 200})));
        let tokens = attempt_tokens(Some(&counters)).unwrap();
        assert_eq!(
            (tokens.context_used, tokens.context_window),
            (Some(200), Some(200))
        );
        let below = counters_from(&object(json!({"context_used": 50, "context_window": 200})));
        assert_eq!(attempt_tokens(Some(&below)).unwrap().context_used, Some(50));
    }

    #[test]
    fn attempt_tokens_leave_the_context_used_when_the_window_is_unknown() {
        let counters = counters_from(&object(json!({"context_used": 500})));
        let tokens = attempt_tokens(Some(&counters)).unwrap();
        assert_eq!(
            (tokens.context_used, tokens.context_window),
            (Some(500), None)
        );
    }

    #[test]
    fn a_usage_converts_field_by_field() {
        let usage = Usage {
            input: Some(17),
            context_window: Some(200),
            ..Usage::default()
        };
        let snapshot = TokenSnapshot::from(&usage);
        assert_eq!(snapshot.get("input"), Some(17));
        assert_eq!(snapshot.get("context_window"), Some(200));
        assert_eq!(snapshot.get("output"), None);
        assert_eq!(snapshot.get("no_such_key"), None);
    }
}
