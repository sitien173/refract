//! Port of `server/src/refract/runner/session_scope.py`: the session key that a job runs under, for worker
//! isolation and shared plan sessions. The functions live in `store::sessions`, as in Python.

pub use crate::store::sessions::{
    job_session_key, phase_session, plan_session, resolve_session_key,
};

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::*;
    use crate::store::Row;

    fn state(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn reuse_keys_equal_the_slug_phase_forms() {
        assert_eq!(phase_session("plan", Some(3)), "plan:phase:3");
        assert_eq!(plan_session("plan"), "plan:phase:*");
        assert_eq!(phase_session("plan", None), "plan");
    }

    #[test]
    fn a_phase_job_shares_the_plan_key_unless_isolation_is_asked_for() {
        assert_eq!(resolve_session_key("plan", None, &state(json!({}))), None);
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({}))).as_deref(),
            Some("plan:phase:*")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"session": "fresh"}))).as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"parallel": "workspaces"})))
                .as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(2), &state(json!({"wave": [2, 3]}))).as_deref(),
            Some("plan:phase:2")
        );
        assert_eq!(
            resolve_session_key("plan", Some(4), &state(json!({"wave": [2, 3]}))).as_deref(),
            Some("plan:phase:*")
        );
    }

    #[test]
    fn a_job_uses_its_stored_key_or_the_phase_session() {
        let mut record = Row::new();
        record.insert("session".into(), json!("s"));
        record.insert("phase".into(), json!(5));
        record.insert("session_key".into(), Value::Null);
        assert_eq!(job_session_key(&record), "s:phase:5");
        record.insert("session_key".into(), json!("plan:phase:*"));
        assert_eq!(job_session_key(&record), "plan:phase:*");
    }

    #[test]
    fn phase_session_scopes_board_phases_and_leaves_unphased_sessions_unchanged() {
        for (session, phase, expected) in [
            ("plan", None, "plan"),
            ("plan", Some(1), "plan:phase:1"),
            ("plan", Some(2), "plan:phase:2"),
            ("plan", Some(0), "plan:phase:0"),
        ] {
            assert_eq!(phase_session(session, phase), expected, "{phase:?}");
        }
    }

    #[test]
    fn resolve_session_key_isolates_concurrent_or_fresh_phases_and_shares_the_plan_key_otherwise() {
        let cases: [(Option<i64>, Value, Option<&str>, &str); 12] = [
            (None, json!({}), None, "unphased"),
            (None, json!({"session": "fresh"}), None, "unphased-fresh"),
            (
                Some(2),
                json!({"session": "fresh"}),
                Some("plan:phase:2"),
                "fresh",
            ),
            (
                Some(2),
                json!({"parallel": "workspaces"}),
                Some("plan:phase:2"),
                "workspaces",
            ),
            (
                Some(2),
                json!({"parallel": "workspaces", "session": "long-lived"}),
                Some("plan:phase:2"),
                "workspaces-overrides-long-lived",
            ),
            (
                Some(2),
                json!({"wave": [1, 2]}),
                Some("plan:phase:2"),
                "multi-phase-wave",
            ),
            (
                Some(3),
                json!({"wave": [1, 2]}),
                Some("plan:phase:*"),
                "phase-outside-wave",
            ),
            (
                Some(2),
                json!({"wave": [2]}),
                Some("plan:phase:*"),
                "single-phase-wave",
            ),
            (
                Some(2),
                json!({"wave": []}),
                Some("plan:phase:*"),
                "empty-wave",
            ),
            (
                Some(2),
                json!({"session": "long-lived"}),
                Some("plan:phase:*"),
                "long-lived",
            ),
            (
                Some(2),
                json!({"parallel": "wave"}),
                Some("plan:phase:*"),
                "parallel-wave",
            ),
            (Some(2), json!({}), Some("plan:phase:*"), "missing-session"),
        ];
        for (phase, board_state, expected, id) in cases {
            assert_eq!(
                resolve_session_key("plan", phase, &state(board_state)).as_deref(),
                expected,
                "{id}"
            );
        }
    }

    #[test]
    fn job_session_key_reads_the_stored_key_and_falls_back_to_the_phase_session() {
        let cases = [
            (
                json!({"session": "plan", "phase": 2, "session_key": "plan:phase:*"}),
                "plan:phase:*",
            ),
            (
                json!({"session": "plan", "phase": 2, "session_key": null}),
                "plan:phase:2",
            ),
            (
                json!({"session": "plan", "phase": null, "session_key": null}),
                "plan",
            ),
        ];
        for (record, expected) in cases {
            let record: Row = record.as_object().cloned().unwrap();
            assert_eq!(job_session_key(&record), expected);
        }
    }
}
