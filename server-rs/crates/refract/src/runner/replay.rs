//! Port of `server/src/refract/runner/replay.py`: replay safety and the next-step table of the attempt loop.
//!
//! An attempt is replay safe, so the server may run it again on its own, only when all three hold: the target
//! streams events, no `tool.started` event occurred, and the worker asked no question during the attempt.
//! Streaming is decided per attempt by the capability probe, never by backend name.

use crate::config::RetryPolicy;

/// The prompt of the single resume attempt.
pub const RESUME_PROMPT: &str = "Your previous turn stopped because of a provider error. Continue the task from where you stopped. Do not repeat completed steps. Give your final answer in the format the task requires.";

/// Why an attempt ran, as the `attempts.reason` column stores it after the first attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Retry,
    FreshSession,
    Fallback,
    Resume,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Retry => "retry",
            Reason::FreshSession => "fresh_session",
            Reason::Fallback => "fallback",
            Reason::Resume => "resume",
        }
    }
}

pub fn replay_safe(streams: bool, tool_started: bool, asked_question: bool) -> bool {
    streams && !tool_started && !asked_question
}

/// A failure matches by `retry.codes` or by a `retry.patterns` substring. A policy with neither matches nothing.
pub fn matches_retry_policy(policy: &RetryPolicy, error_code: &str, error: &str) -> bool {
    if !error_code.is_empty() && policy.codes.iter().any(|code| code == error_code) {
        return true;
    }
    let text = error.to_lowercase();
    !text.is_empty()
        && policy
            .patterns
            .iter()
            .any(|pattern| text.contains(&pattern.to_lowercase()))
}

/// The facts of a finished attempt that the next-step table reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub outcome: String,
    pub failure_kind: Option<String>,
    pub error_code: String,
    pub error: String,
    pub replay_safe: bool,
    pub session_id: String,
    pub streams: bool,
}

/// A transient failure of a streaming target that gave a session ID. A timeout leaves the conversation unknown.
fn resumable(attempt: &Attempt) -> bool {
    attempt.failure_kind.as_deref() == Some("transient")
        && attempt.streams
        && !attempt.session_id.is_empty()
        && !matches!(attempt.error_code.as_str(), "timeout" | "idle_timeout")
}

/// The inputs of `next_step` besides the attempt.
#[derive(Clone, Copy, Debug)]
pub struct StepContext<'a> {
    pub policy: &'a RetryPolicy,
    pub retries_done: u64,
    pub fresh_used: bool,
    pub target_remains: bool,
    pub cancelled: bool,
    pub resume_used: bool,
}

/// The first matching row of the attempt table, or `None` to finish the job.
pub fn next_step(attempt: &Attempt, context: &StepContext<'_>) -> Option<Reason> {
    if context.cancelled || attempt.outcome == "SUCCESS" || context.resume_used {
        return None;
    }
    if !attempt.replay_safe {
        return resumable(attempt).then_some(Reason::Resume);
    }
    if context.retries_done < context.policy.attempts
        && matches_retry_policy(context.policy, &attempt.error_code, &attempt.error)
    {
        return Some(Reason::Retry);
    }
    if attempt.failure_kind.as_deref() == Some("context_overflow") && !context.fresh_used {
        return Some(Reason::FreshSession);
    }
    if matches!(
        attempt.failure_kind.as_deref(),
        Some("transient" | "target_fatal")
    ) && context.target_remains
    {
        return Some(Reason::Fallback);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TargetConfig;
    use crate::runner::attempts::harness::*;
    use crate::runner::drivers::DriverResult;

    fn retry() -> RetryPolicy {
        retry_policy()
    }

    fn attempt(outcome: &str, kind: &str, code: &str, safe: bool) -> Attempt {
        Attempt {
            outcome: outcome.to_owned(),
            failure_kind: Some(kind.to_owned()),
            error_code: code.to_owned(),
            error: String::new(),
            replay_safe: safe,
            session_id: String::new(),
            streams: true,
        }
    }

    fn context(policy: &RetryPolicy) -> StepContext<'_> {
        StepContext {
            policy,
            retries_done: 0,
            fresh_used: false,
            target_remains: true,
            cancelled: false,
            resume_used: false,
        }
    }

    fn resumable_attempt() -> Attempt {
        Attempt {
            session_id: "sid-1".to_owned(),
            ..attempt("RETRYABLE", "transient", "rate_limit", false)
        }
    }

    #[test]
    fn replay_safe_needs_all_three_conditions() {
        assert!(replay_safe(true, false, false));
        assert!(!replay_safe(false, false, false));
        assert!(!replay_safe(true, true, false));
        assert!(!replay_safe(true, false, true));
    }

    #[test]
    fn retry_policy_matches_code_or_pattern_only() {
        let policy = RetryPolicy {
            attempts: 1,
            codes: vec!["rate_limit".to_owned()],
            patterns: vec!["Overloaded".to_owned()],
        };
        assert!(matches_retry_policy(&policy, "rate_limit", ""));
        assert!(matches_retry_policy(
            &policy,
            "other",
            "server is overloaded"
        ));
        assert!(!matches_retry_policy(&policy, "other", "boom"));
        let empty = RetryPolicy {
            attempts: 1,
            codes: Vec::new(),
            patterns: Vec::new(),
        };
        assert!(!matches_retry_policy(&empty, "rate_limit", "overloaded"));
    }

    #[test]
    fn next_step_never_reruns_an_unsafe_attempt() {
        let policy = retry();
        for (kind, outcome) in [("transient", "RETRYABLE"), ("target_fatal", "TARGET_FATAL")] {
            let unsafe_attempt = attempt(outcome, kind, "rate_limit", false);
            for fresh_used in [false, true] {
                let step = next_step(
                    &unsafe_attempt,
                    &StepContext {
                        fresh_used,
                        ..context(&policy)
                    },
                );
                assert_eq!(step, None, "{kind} {fresh_used}");
            }
        }
        let overflow = attempt("RETRYABLE", "context_overflow", "context_overflow", false);
        assert_eq!(next_step(&overflow, &context(&policy)), None);
    }

    #[test]
    fn next_step_order_is_retry_then_fresh_then_fallback() {
        let policy = retry();
        let safe = attempt("RETRYABLE", "transient", "rate_limit", true);
        assert_eq!(next_step(&safe, &context(&policy)), Some(Reason::Retry));
        let exhausted = StepContext {
            retries_done: 2,
            ..context(&policy)
        };
        assert_eq!(next_step(&safe, &exhausted), Some(Reason::Fallback));
        let overflow = attempt("RETRYABLE", "context_overflow", "context_overflow", true);
        let overflow_policy = RetryPolicy {
            attempts: 2,
            codes: vec!["context_overflow".to_owned()],
            patterns: Vec::new(),
        };
        assert_eq!(
            next_step(&overflow, &context(&overflow_policy)),
            Some(Reason::Retry)
        );
        assert_eq!(
            next_step(&overflow, &context(&policy)),
            Some(Reason::FreshSession)
        );
        let fresh_used = StepContext {
            fresh_used: true,
            ..context(&policy)
        };
        assert_eq!(next_step(&overflow, &fresh_used), None);
        let cancelled = StepContext {
            cancelled: true,
            ..context(&policy)
        };
        assert_eq!(next_step(&safe, &cancelled), None);
    }

    #[test]
    fn matching_retry_code_wins_over_fresh_session_and_fallback() {
        for (kind, outcome, code) in [
            ("context_overflow", "RETRYABLE", "context_overflow"),
            ("target_fatal", "TARGET_FATAL", "rate_limit"),
        ] {
            let failed = attempt(outcome, kind, code, true);
            let policy = RetryPolicy {
                attempts: 1,
                codes: vec![code.to_owned()],
                patterns: Vec::new(),
            };
            assert_eq!(
                next_step(&failed, &context(&policy)),
                Some(Reason::Retry),
                "{kind}"
            );
            let expected = if kind == "context_overflow" {
                Reason::FreshSession
            } else {
                Reason::Fallback
            };
            let done = StepContext {
                retries_done: 1,
                ..context(&policy)
            };
            assert_eq!(next_step(&failed, &done), Some(expected), "{kind}");
        }
    }

    #[test]
    fn resume_prompt_is_the_fixed_text() {
        assert_eq!(
            RESUME_PROMPT,
            "Your previous turn stopped because of a provider error. Continue the task from where you stopped. Do not repeat completed steps. Give your final answer in the format the task requires."
        );
    }

    #[test]
    fn row2_a_transient_failure_after_a_tool_with_a_session_id_resumes() {
        let policy = retry();
        assert_eq!(
            next_step(&resumable_attempt(), &context(&policy)),
            Some(Reason::Resume)
        );
    }

    #[test]
    fn row2_resume_wins_over_a_matching_retry_policy_and_a_remaining_target() {
        // The policy matches rate_limit and a target remains, yet the attempt is not replay safe.
        let policy = retry();
        let step = next_step(&resumable_attempt(), &context(&policy));
        assert_eq!(step, Some(Reason::Resume));
        assert!(matches_retry_policy(&policy, "rate_limit", ""));
    }

    #[test]
    fn row3_an_unsafe_attempt_that_row2_excludes_finishes_the_job() {
        let policy = retry();
        let base = resumable_attempt;
        let cases: Vec<(&str, Attempt)> = vec![
            (
                "empty-session-id",
                Attempt {
                    session_id: String::new(),
                    ..base()
                },
            ),
            (
                "no-streaming",
                Attempt {
                    streams: false,
                    ..base()
                },
            ),
            (
                "timeout",
                Attempt {
                    error_code: "timeout".to_owned(),
                    ..base()
                },
            ),
            (
                "idle-timeout",
                Attempt {
                    error_code: "idle_timeout".to_owned(),
                    ..base()
                },
            ),
            (
                "context-overflow",
                Attempt {
                    failure_kind: Some("context_overflow".to_owned()),
                    error_code: "context_overflow".to_owned(),
                    ..base()
                },
            ),
            (
                "target-fatal",
                Attempt {
                    outcome: "TARGET_FATAL".to_owned(),
                    failure_kind: Some("target_fatal".to_owned()),
                    ..base()
                },
            ),
            (
                "request-fatal",
                Attempt {
                    outcome: "REQUEST_FATAL".to_owned(),
                    failure_kind: Some("request_fatal".to_owned()),
                    error_code: "execution_error".to_owned(),
                    ..base()
                },
            ),
        ];
        for (name, case) in cases {
            assert_eq!(next_step(&case, &context(&policy)), None, "{name}");
        }
    }

    #[test]
    fn row1_a_used_resume_a_cancel_or_a_success_finishes_the_job_before_a_resume() {
        let policy = retry();
        let used = StepContext {
            resume_used: true,
            ..context(&policy)
        };
        assert_eq!(next_step(&resumable_attempt(), &used), None);
        let cancelled = StepContext {
            cancelled: true,
            ..context(&policy)
        };
        assert_eq!(next_step(&resumable_attempt(), &cancelled), None);
        let success = Attempt {
            outcome: "SUCCESS".to_owned(),
            failure_kind: None,
            error_code: String::new(),
            ..resumable_attempt()
        };
        assert_eq!(next_step(&success, &context(&policy)), None);
    }

    #[test]
    fn row1_a_used_resume_finishes_the_job_even_for_a_replay_safe_failure() {
        let policy = retry();
        let safe = Attempt {
            replay_safe: true,
            ..resumable_attempt()
        };
        let used = StepContext {
            resume_used: true,
            ..context(&policy)
        };
        assert_eq!(next_step(&safe, &used), None);
    }

    #[test]
    fn replay_safe_rows_do_not_change_when_resume_is_not_used() {
        let policy = retry();
        let safe = Attempt {
            replay_safe: true,
            ..resumable_attempt()
        };
        assert_eq!(next_step(&safe, &context(&policy)), Some(Reason::Retry));
        let exhausted = StepContext {
            retries_done: 2,
            ..context(&policy)
        };
        assert_eq!(next_step(&safe, &exhausted), Some(Reason::Fallback));
        let overflow = Attempt {
            replay_safe: true,
            failure_kind: Some("context_overflow".to_owned()),
            error_code: "context_overflow".to_owned(),
            ..resumable_attempt()
        };
        assert_eq!(
            next_step(&overflow, &context(&policy)),
            Some(Reason::FreshSession)
        );
    }

    // The replay_safe column on every automatic re-run path.

    fn path(name: &str) -> (Vec<TargetConfig>, DriverResult) {
        match name {
            "retry" => (vec![target_retry("a")], transient()),
            "fresh_session" => (vec![target("a"), target("b")], overflow()),
            _ => (vec![target("a"), target("b")], transient()),
        }
    }

    #[tokio::test]
    async fn no_automatic_rerun_on_any_path_when_a_condition_fails() {
        for name in ["retry", "fresh_session", "fallback"] {
            for condition in ["tool_started", "question", "non_streaming"] {
                let (targets, failure) = path(name);
                let failing: Vec<String> = if condition == "non_streaming" {
                    targets.iter().map(|target| target.id.clone()).collect()
                } else {
                    Vec::new()
                };
                let failing: Vec<&str> = failing.iter().map(String::as_str).collect();
                let step = Step {
                    tool: condition == "tool_started",
                    ask: condition == "question",
                    ..Step::new(failure)
                };
                let drivers =
                    ScriptedDrivers::with_probe_fails(vec![step, Step::new(ok())], &failing);
                let fixture = Fixture::new(drivers, targets).await;

                let ran = fixture.go().await;

                assert_eq!(ran.state(), "failed", "{name} {condition}");
                let rows: Vec<(String, Option<i64>)> =
                    ran.rows.iter().map(|row| (row.0.clone(), row.4)).collect();
                assert_eq!(
                    rows,
                    vec![("initial".to_owned(), Some(0))],
                    "{name} {condition}"
                );
            }
        }
    }

    #[tokio::test]
    async fn replay_safe_follows_a_passing_probe_for_any_backend() {
        for backend in ["claude", "codex", "pi", "agy"] {
            let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
            let targets = vec![target_with("a", backend), target_with("b", backend)];
            let fixture = Fixture::new(drivers, targets).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "succeeded", "{backend}");
            let rows: Vec<(String, String, Option<i64>)> = ran
                .rows
                .iter()
                .map(|row| (row.0.clone(), row.1.clone(), row.4))
                .collect();
            assert_eq!(
                rows,
                vec![
                    ("initial".to_owned(), "a".to_owned(), Some(1)),
                    ("fallback".to_owned(), "b".to_owned(), Some(1))
                ],
                "{backend}"
            );
        }
    }

    #[tokio::test]
    async fn built_in_target_with_a_failing_probe_is_unsafe_and_never_rerun() {
        for backend in ["claude", "codex", "pi", "agy"] {
            let drivers = ScriptedDrivers::with_probe_fails(
                vec![Step::new(transient()), Step::new(ok())],
                &["a"],
            );
            let mut a = target_with("a", backend);
            a.retry = retry();
            let fixture = Fixture::new(drivers.clone(), vec![a, target_with("b", backend)]).await;

            let ran = fixture.go().await;

            assert_eq!(ran.state(), "failed", "{backend}");
            let rows: Vec<(String, String, Option<i64>)> = ran
                .rows
                .iter()
                .map(|row| (row.0.clone(), row.1.clone(), row.4))
                .collect();
            assert_eq!(
                rows,
                vec![("initial".to_owned(), "a".to_owned(), Some(0))],
                "{backend}"
            );
            assert_eq!(drivers.calls(), pairs(&[("a", "")]));
        }
    }
}
