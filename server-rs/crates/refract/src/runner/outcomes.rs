//! Port of `server/src/refract/runner/outcomes.py`: failure classification and the terminal-commit fields of one
//! attempt, shared by the attempt loop and the job runner.

use serde_json::{Map, Value};

use crate::config::TargetConfig;
use crate::runner::drivers::{DriverOutcome, DriverResult};
use crate::runner::tokens::{TokenCounters, attempt_tokens};

/// The failure kind that a result records, or `None` for a success.
pub fn failure_kind(result: &DriverResult, circuit_open: bool) -> Option<&'static str> {
    if result.outcome == DriverOutcome::Success {
        return None;
    }
    if result.outcome == DriverOutcome::Cancelled {
        return Some("cancelled");
    }
    if circuit_open || result.error_code == "circuit_open" {
        return Some("circuit_open");
    }
    if result.error_code == "context_overflow" {
        return Some("context_overflow");
    }
    if result.error_code == "configuration_error" {
        return Some("request_fatal");
    }
    Some(match result.outcome {
        DriverOutcome::TargetFatal => "target_fatal",
        DriverOutcome::Retryable => "transient",
        _ => "request_fatal",
    })
}

/// The final attempt's fields for the terminal commit of the job.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptOutcome {
    pub failure_kind: Option<&'static str>,
    pub model: String,
    pub duration_ms: Option<i64>,
    pub tokens: Option<crate::runner::tokens::TokenSnapshot>,
    pub replay_safe: Option<bool>,
}

impl AttemptOutcome {
    /// The fields as a JSON object. `replay_safe` is present only when it is set, as in Python.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("failure_kind".into(), self.failure_kind.into());
        object.insert("model".into(), self.model.clone().into());
        object.insert("duration_ms".into(), self.duration_ms.into());
        object.insert(
            "tokens".into(),
            self.tokens
                .as_ref()
                .map_or(Value::Null, |tokens| tokens.to_json()),
        );
        if let Some(replay_safe) = self.replay_safe {
            object.insert("replay_safe".into(), replay_safe.into());
        }
        Value::Object(object)
    }
}

/// The final attempt's fields for the job's terminal commit.
pub fn attempt_outcome(
    result: &DriverResult,
    target: Option<&TargetConfig>,
    duration_ms: Option<i64>,
    replay_safe: Option<bool>,
    circuit_open: bool,
    attempt_tokens_list: &[TokenCounters],
) -> AttemptOutcome {
    let model = match (&result.model, target) {
        (Some(model), _) => model.clone(),
        (None, Some(target)) => target.model.clone(),
        (None, None) => String::new(),
    };
    AttemptOutcome {
        failure_kind: failure_kind(result, circuit_open),
        model,
        duration_ms,
        tokens: attempt_tokens(attempt_tokens_list.last()),
        replay_safe,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::runner::tokens::TokenSnapshot;

    fn result(outcome: DriverOutcome, error_code: &str) -> DriverResult {
        DriverResult::new(outcome, "", "", "", error_code)
    }

    #[test]
    fn a_success_has_no_failure_kind() {
        assert_eq!(
            failure_kind(&result(DriverOutcome::Success, ""), false),
            None
        );
        assert_eq!(
            failure_kind(&result(DriverOutcome::Success, ""), true),
            None
        );
    }

    #[test]
    fn a_cancelled_result_is_cancelled_even_when_the_circuit_is_open() {
        assert_eq!(
            failure_kind(&result(DriverOutcome::Cancelled, "cancelled"), true),
            Some("cancelled")
        );
    }

    #[test]
    fn an_open_circuit_or_its_error_code_is_circuit_open() {
        assert_eq!(
            failure_kind(&result(DriverOutcome::Retryable, ""), true),
            Some("circuit_open")
        );
        assert_eq!(
            failure_kind(&result(DriverOutcome::TargetFatal, "circuit_open"), false),
            Some("circuit_open")
        );
    }

    #[test]
    fn the_failure_kind_follows_the_error_code_then_the_outcome() {
        let cases = [
            (
                DriverOutcome::Retryable,
                "context_overflow",
                "context_overflow",
            ),
            (
                DriverOutcome::TargetFatal,
                "context_overflow",
                "context_overflow",
            ),
            (
                DriverOutcome::TargetFatal,
                "configuration_error",
                "request_fatal",
            ),
            (
                DriverOutcome::Retryable,
                "configuration_error",
                "request_fatal",
            ),
            (DriverOutcome::TargetFatal, "auth", "target_fatal"),
            (DriverOutcome::Retryable, "timeout", "transient"),
            (DriverOutcome::RequestFatal, "bad_cwd", "request_fatal"),
            (DriverOutcome::RequestFatal, "", "request_fatal"),
        ];
        for (outcome, code, expected) in cases {
            assert_eq!(
                failure_kind(&result(outcome, code), false),
                Some(expected),
                "{outcome:?} {code}"
            );
        }
    }

    #[test]
    fn the_model_comes_from_the_result_then_the_target_then_nothing() {
        let mut target = TargetConfig::new("t", "claude");
        target.model = "target-model".into();
        let mut reported = result(DriverOutcome::Success, "");
        reported.model = Some("reported-model".into());
        let plain = result(DriverOutcome::Success, "");

        let from_result = attempt_outcome(&reported, Some(&target), None, None, false, &[]);
        let from_target = attempt_outcome(&plain, Some(&target), None, None, false, &[]);
        let neither = attempt_outcome(&plain, None, None, None, false, &[]);

        assert_eq!(from_result.model, "reported-model");
        assert_eq!(from_target.model, "target-model");
        assert_eq!(neither.model, "");
    }

    #[test]
    fn the_outcome_json_keeps_the_python_keys_and_omits_an_unset_replay_flag() {
        let plain = result(DriverOutcome::Retryable, "timeout");
        let outcome = attempt_outcome(&plain, None, Some(1200), None, false, &[]);
        assert_eq!(
            outcome.to_json(),
            json!({"failure_kind": "transient", "model": "", "duration_ms": 1200, "tokens": null})
        );
        let json = outcome.to_json();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["failure_kind", "model", "duration_ms", "tokens"]);

        let flagged = attempt_outcome(&plain, None, None, Some(false), false, &[]);
        assert_eq!(flagged.to_json()["replay_safe"], json!(false));
        assert_eq!(flagged.to_json()["duration_ms"], json!(null));
    }

    #[test]
    fn the_tokens_are_the_last_counters_capped_at_the_window() {
        let mut first = TokenCounters::new();
        first.record_totals(Some(1), None, None, None);
        let mut last = TokenCounters::new();
        last.record_totals(Some(5), Some(6), None, None);
        last.record_context(Some(900), Some(100));

        let outcome = attempt_outcome(
            &result(DriverOutcome::Success, ""),
            None,
            None,
            None,
            false,
            &[first, last],
        );

        assert_eq!(
            outcome.tokens,
            Some(TokenSnapshot {
                input: Some(5),
                output: Some(6),
                context_used: Some(100),
                context_window: Some(100),
                ..TokenSnapshot::default()
            })
        );
    }
}
