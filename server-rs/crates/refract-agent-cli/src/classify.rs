//! Port of `coding_agent_cli/_classify.py`: map transport `RunFacts` and driver `Facts` to a classified `RunResult`.
//!
//! Rows follow the design's outcome precedence. The first matching row wins.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::driver::Facts;
use crate::types::{Diagnostic, ErrorCode, Outcome, RunResult, py_strip};

/// Why the run stopped. The transport latches the first cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StopCause {
    #[default]
    Exited,
    Cancelled,
    Timeout,
    IdleTimeout,
}

const CLI_KEYWORD_ORDER: [ErrorCode; 4] = [
    ErrorCode::Auth,
    ErrorCode::InvalidModel,
    ErrorCode::ContextOverflow,
    ErrorCode::ServiceError,
];

fn keywords(code: ErrorCode) -> &'static [&'static str] {
    match code {
        ErrorCode::Auth => &[
            "authentication",
            "unauthorized",
            "forbidden",
            "api key",
            "not logged in",
            "not logged",
            "login required",
            "auth_unavailable",
        ],
        ErrorCode::InvalidModel => &["invalid model", "unknown model", "not a valid model"],
        ErrorCode::ContextOverflow => &["context_length_exceeded"],
        ErrorCode::ServiceError => &[
            "overloaded",
            "rate limit",
            "rate_limit",
            "too many requests",
            "internal server error",
            "service unavailable",
            "bad gateway",
        ],
        _ => &[],
    }
}

static CONTEXT_OVERFLOW_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bcontext_length_exceeded\b").expect("valid regex"));
static MODEL_NOT_FOUND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bmodel\s+"[^"]+"\s+not\s+found\b"#).expect("valid regex"));
static HTTP_STATUS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:http(?:/[0-9](?:\.[0-9])?)?(?:\s+error)?|status(?:\s+code)?)\s*[:=]?\s*"?([1-5][0-9]{2})\b|"(?:status|status_code|statuscode)"\s*:\s*([0-9]{3})\b"#,
    )
    .expect("valid regex")
});

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace("node_tls_reject_unauthorized", "")
}

fn http_codes_from_text(text: &str) -> HashSet<ErrorCode> {
    HTTP_STATUS_RE
        .captures_iter(text)
        .filter_map(|captures| {
            let digits = captures.get(1).or_else(|| captures.get(2))?;
            http_status_code(digits.as_str().parse().ok())
        })
        .collect()
}

/// Return the first CLI `ErrorCode` whose keywords appear in `text`, in precedence order, or `None`.
pub fn keyword_code(text: &str) -> Option<ErrorCode> {
    let lowered = normalize(text);
    if py_strip(&lowered).is_empty() {
        return None;
    }
    let http_codes = http_codes_from_text(&lowered);
    for code in CLI_KEYWORD_ORDER {
        if code == ErrorCode::ContextOverflow {
            if CONTEXT_OVERFLOW_RE.is_match(&lowered) {
                return Some(code);
            }
        } else if (code == ErrorCode::InvalidModel && MODEL_NOT_FOUND_RE.is_match(&lowered))
            || keywords(code).iter().any(|token| lowered.contains(token))
            || http_codes.contains(&code)
        {
            return Some(code);
        }
    }
    None
}

/// Map a CLI-reported HTTP status to an `ErrorCode`, or `None`.
pub fn http_status_code(status: Option<i64>) -> Option<ErrorCode> {
    match status? {
        401 | 403 => Some(ErrorCode::Auth),
        429 | 500..=599 => Some(ErrorCode::ServiceError),
        _ => None,
    }
}

/// Transport and supervision facts collected for one run.
#[derive(Debug, Clone, Default)]
pub struct RunFacts {
    pub stop_cause: StopCause,
    pub returncode: Option<i64>,
    pub stderr_tail: String,
    pub request_error: Option<Diagnostic>,
    pub spawn_error: Option<Diagnostic>,
    pub stdin_failed: Option<String>,
    pub parser_error: Option<String>,
    pub cleanup_incomplete: bool,
    pub line_too_long: bool,
    pub duration_s: f64,
}

fn message(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| py_strip(part))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Return structured `Facts.error` if set, else keyword-match `Facts.error_text` and `stderr_tail`.
fn cli_diagnostic(run: &RunFacts, facts: &Facts) -> Option<Diagnostic> {
    if let Some(error) = &facts.error {
        return Some(error.clone());
    }
    let combined = message(&[&facts.error_text, &run.stderr_tail]);
    keyword_code(&combined).map(|code| Diagnostic::new(code, combined))
}

fn build_warnings(run: &RunFacts, extra: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    if run.line_too_long {
        warnings.push(Diagnostic::new(
            ErrorCode::LineTooLong,
            "a line exceeded max_line_bytes and was discarded",
        ));
    }
    if run.cleanup_incomplete {
        warnings.push(Diagnostic::new(
            ErrorCode::CleanupIncomplete,
            "process cleanup did not complete before deadline",
        ));
    }
    warnings.extend(extra);
    warnings
}

fn result(
    run: &RunFacts,
    facts: &Facts,
    text: &str,
    outcome: Outcome,
    error: Option<Diagnostic>,
    extra_warnings: Vec<Diagnostic>,
) -> RunResult {
    RunResult {
        outcome,
        text: text.to_string(),
        session_id: facts.session_id.clone().filter(|id| !id.is_empty()),
        model: facts.model.clone(),
        usage: facts.usage.clone(),
        cost_usd: facts.cost_usd,
        duration_s: run.duration_s,
        num_turns: facts.num_turns,
        stop_reason: facts.stop_reason.clone(),
        returncode: run.returncode,
        error,
        warnings: build_warnings(run, extra_warnings),
    }
}

/// Classify one run into a `RunResult` according to the design's 12-row precedence table.
pub fn classify(run: &RunFacts, facts: &Facts, text: &str) -> RunResult {
    let text = facts.final_text.as_deref().unwrap_or(text);
    let finish = |outcome: Outcome, error: Diagnostic| {
        result(run, facts, text, outcome, Some(error), Vec::new())
    };

    // Row 1: latched stop cause is cancelled.
    if run.stop_cause == StopCause::Cancelled {
        return finish(
            Outcome::Cancelled,
            Diagnostic::new(ErrorCode::Cancelled, "run cancelled"),
        );
    }
    // Row 2: validation failure or RequestError.
    if let Some(error) = &run.request_error {
        return finish(Outcome::RequestFatal, error.clone());
    }
    // Row 3: executable missing or spawn denied.
    if let Some(error) = &run.spawn_error {
        return finish(Outcome::AgentFatal, error.clone());
    }

    let cli = cli_diagnostic(run, facts);

    // Row 4: auth failure.
    if let Some(cli) = cli.as_ref().filter(|cli| cli.code == ErrorCode::Auth) {
        return finish(Outcome::AgentFatal, cli.clone());
    }
    // Row 5: invalid model, invalid prompt, or context overflow.
    if let Some(cli) = cli.as_ref().filter(|cli| {
        matches!(
            cli.code,
            ErrorCode::InvalidModel | ErrorCode::InvalidPrompt | ErrorCode::ContextOverflow
        )
    }) {
        return finish(Outcome::RequestFatal, cli.clone());
    }
    // Row 6: parser raised.
    if let Some(parser_error) = &run.parser_error {
        return finish(
            Outcome::AgentFatal,
            Diagnostic::new(ErrorCode::ParserError, parser_error.clone()),
        );
    }
    // Row 7: CLI reports a caller-set limit.
    if let Some(cli) = cli
        .as_ref()
        .filter(|cli| matches!(cli.code, ErrorCode::MaxTurns | ErrorCode::Budget))
    {
        return finish(Outcome::LimitReached, cli.clone());
    }
    // Row 8: latched stop cause is a deadline.
    if matches!(run.stop_cause, StopCause::Timeout | StopCause::IdleTimeout) {
        let diagnostic = if run.stop_cause == StopCause::Timeout {
            Diagnostic::new(ErrorCode::Timeout, "run timed out")
        } else {
            Diagnostic::new(ErrorCode::IdleTimeout, "run idle-timed out")
        };
        return finish(Outcome::Retryable, diagnostic);
    }
    // Row 9: HTTP 5xx, overload, or rate limit.
    if let Some(cli) = cli
        .as_ref()
        .filter(|cli| cli.code == ErrorCode::ServiceError)
    {
        return finish(Outcome::Retryable, cli.clone());
    }
    // Row 10: stdin failure, nonzero exit, or structured failure.
    if let Some(stdin_failed) = &run.stdin_failed {
        let text_message = if stdin_failed.is_empty() {
            "failed to write prompt to stdin"
        } else {
            stdin_failed.as_str()
        };
        return finish(
            Outcome::Retryable,
            Diagnostic::new(ErrorCode::StdinFailed, text_message),
        );
    }
    if let Some(error) = &facts.error {
        return finish(Outcome::Retryable, error.clone());
    }
    if let Some(returncode) = run.returncode.filter(|code| *code != 0) {
        let status = format!("command exited with status {returncode}");
        return finish(
            Outcome::Retryable,
            Diagnostic::new(
                ErrorCode::ExecutionError,
                message(&[&status, &facts.error_text, &run.stderr_tail]),
            ),
        );
    }
    // Row 11: no text.
    if py_strip(text).is_empty() {
        return finish(
            Outcome::Retryable,
            Diagnostic::new(
                ErrorCode::NoOutput,
                message(&[
                    "the CLI produced no assistant text",
                    &facts.error_text,
                    &run.stderr_tail,
                ]),
            ),
        );
    }
    // Row 12: otherwise.
    let mut extra = Vec::new();
    if facts.session_id.as_deref().is_none_or(str::is_empty) {
        extra.push(Diagnostic::new(
            ErrorCode::NoSessionId,
            "the CLI reported no session ID",
        ));
    }
    result(run, facts, text, Outcome::Success, None, extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts_with_text(error_text: &str) -> Facts {
        Facts {
            error_text: error_text.into(),
            ..Facts::default()
        }
    }

    fn classify_code(run: &RunFacts, facts: &Facts, text: &str) -> (Outcome, Option<ErrorCode>) {
        let result = classify(run, facts, text);
        (result.outcome, result.error.map(|error| error.code))
    }

    #[test]
    fn keyword_code_follows_the_precedence_order() {
        assert_eq!(
            keyword_code("Not logged in. Run `codex login`"),
            Some(ErrorCode::Auth)
        );
        assert_eq!(
            keyword_code("invalid model and rate limit"),
            Some(ErrorCode::InvalidModel)
        );
        assert_eq!(
            keyword_code("error: context_length_exceeded"),
            Some(ErrorCode::ContextOverflow)
        );
        assert_eq!(
            keyword_code("The model \"x\" not found"),
            Some(ErrorCode::InvalidModel)
        );
        assert_eq!(
            keyword_code("Service Unavailable"),
            Some(ErrorCode::ServiceError)
        );
        assert_eq!(keyword_code("something else"), None);
        assert_eq!(keyword_code("   "), None);
    }

    #[test]
    fn keyword_code_reads_http_status_text() {
        assert_eq!(keyword_code("HTTP 401"), Some(ErrorCode::Auth));
        assert_eq!(
            keyword_code("http/1.1 error: 503"),
            Some(ErrorCode::ServiceError)
        );
        assert_eq!(
            keyword_code("status code 429"),
            Some(ErrorCode::ServiceError)
        );
        assert_eq!(
            keyword_code("{\"status\": 500}"),
            Some(ErrorCode::ServiceError)
        );
        assert_eq!(keyword_code("status 404"), None);
    }

    #[test]
    fn keyword_code_ignores_node_tls_reject_unauthorized() {
        assert_eq!(keyword_code("NODE_TLS_REJECT_UNAUTHORIZED=0"), None);
    }

    #[test]
    fn http_status_code_maps_auth_and_service_statuses() {
        assert_eq!(http_status_code(Some(401)), Some(ErrorCode::Auth));
        assert_eq!(http_status_code(Some(403)), Some(ErrorCode::Auth));
        assert_eq!(http_status_code(Some(429)), Some(ErrorCode::ServiceError));
        assert_eq!(http_status_code(Some(599)), Some(ErrorCode::ServiceError));
        assert_eq!(http_status_code(Some(404)), None);
        assert_eq!(http_status_code(None), None);
    }

    #[test]
    fn row_order_cancelled_then_request_then_spawn() {
        let request_error = Diagnostic::new(ErrorCode::BadCwd, "m");
        let spawn_error = Diagnostic::new(ErrorCode::MissingCli, "m");
        let mut run = RunFacts {
            stop_cause: StopCause::Cancelled,
            request_error: Some(request_error),
            spawn_error: Some(spawn_error),
            ..RunFacts::default()
        };
        let facts = Facts::default();
        assert_eq!(
            classify_code(&run, &facts, ""),
            (Outcome::Cancelled, Some(ErrorCode::Cancelled))
        );
        run.stop_cause = StopCause::Exited;
        assert_eq!(
            classify_code(&run, &facts, ""),
            (Outcome::RequestFatal, Some(ErrorCode::BadCwd))
        );
        run.request_error = None;
        assert_eq!(
            classify_code(&run, &facts, ""),
            (Outcome::AgentFatal, Some(ErrorCode::MissingCli))
        );
    }

    #[test]
    fn cli_diagnostics_outrank_deadlines_and_exit_status() {
        let run = RunFacts {
            stop_cause: StopCause::Timeout,
            returncode: Some(1),
            ..RunFacts::default()
        };
        assert_eq!(
            classify_code(&run, &facts_with_text("Invalid API key"), "x"),
            (Outcome::AgentFatal, Some(ErrorCode::Auth))
        );
        assert_eq!(
            classify_code(&run, &facts_with_text("context_length_exceeded"), "x"),
            (Outcome::RequestFatal, Some(ErrorCode::ContextOverflow))
        );
        assert_eq!(
            classify_code(&run, &Facts::default(), "x"),
            (Outcome::Retryable, Some(ErrorCode::Timeout))
        );
        let run = RunFacts {
            stop_cause: StopCause::IdleTimeout,
            ..RunFacts::default()
        };
        assert_eq!(
            classify_code(&run, &Facts::default(), "x"),
            (Outcome::Retryable, Some(ErrorCode::IdleTimeout))
        );
    }

    #[test]
    fn parser_error_outranks_limits_and_service_errors() {
        let run = RunFacts {
            parser_error: Some("boom".into()),
            ..RunFacts::default()
        };
        let facts = Facts {
            error: Some(Diagnostic::new(ErrorCode::MaxTurns, "m")),
            ..Facts::default()
        };
        let result = classify(&run, &facts, "x");
        assert_eq!(result.outcome, Outcome::AgentFatal);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(ErrorCode::ParserError, "boom"))
        );
        let run = RunFacts::default();
        assert_eq!(
            classify_code(&run, &facts, "x"),
            (Outcome::LimitReached, Some(ErrorCode::MaxTurns))
        );
        let facts = facts_with_text("rate limit");
        assert_eq!(
            classify_code(&run, &facts, "x"),
            (Outcome::Retryable, Some(ErrorCode::ServiceError))
        );
    }

    #[test]
    fn exit_status_stdin_and_empty_output_are_retryable() {
        let facts = facts_with_text("boom");
        let run = RunFacts {
            returncode: Some(3),
            ..RunFacts::default()
        };
        let result = classify(&run, &facts, "");
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::ExecutionError,
                "command exited with status 3\nboom"
            ))
        );
        let run = RunFacts {
            stdin_failed: Some(String::new()),
            returncode: Some(3),
            ..RunFacts::default()
        };
        let result = classify(&run, &facts, "");
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::StdinFailed,
                "failed to write prompt to stdin"
            ))
        );
        let run = RunFacts {
            stderr_tail: " tail \n".into(),
            ..RunFacts::default()
        };
        let result = classify(&run, &Facts::default(), "  ");
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::NoOutput,
                "the CLI produced no assistant text\ntail"
            ))
        );
    }

    #[test]
    fn success_warns_about_a_missing_session_and_keeps_run_warnings() {
        let run = RunFacts {
            line_too_long: true,
            cleanup_incomplete: true,
            ..RunFacts::default()
        };
        let result = classify(&run, &Facts::default(), "hello");
        assert_eq!(result.outcome, Outcome::Success);
        assert_eq!(result.error, None);
        let codes: Vec<ErrorCode> = result.warnings.iter().map(|warning| warning.code).collect();
        assert_eq!(
            codes,
            [
                ErrorCode::LineTooLong,
                ErrorCode::CleanupIncomplete,
                ErrorCode::NoSessionId
            ]
        );
        let facts = Facts {
            session_id: Some("s".into()),
            ..Facts::default()
        };
        assert!(
            classify(&RunFacts::default(), &facts, "hello")
                .warnings
                .is_empty()
        );
    }

    #[test]
    fn final_text_replaces_streamed_text() {
        let facts = Facts {
            final_text: Some("final".into()),
            session_id: Some("s".into()),
            ..Facts::default()
        };
        assert_eq!(
            classify(&RunFacts::default(), &facts, "streamed").text,
            "final"
        );
    }
}
