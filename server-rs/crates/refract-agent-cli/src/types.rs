//! Port of `coding_agent_cli/types.py`: public value types for requests, results, usage, diagnostics, and capabilities.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::Serialize;

/// Normalized error and warning codes produced by validation, transport, and drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadCwd,
    InvalidArgs,
    UnsupportedOption,
    InvalidPrompt,
    MissingCli,
    SpawnFailed,
    Auth,
    InvalidModel,
    ContextOverflow,
    ServiceError,
    MaxTurns,
    Budget,
    Cancelled,
    Timeout,
    IdleTimeout,
    StdinFailed,
    ExecutionError,
    ParserError,
    NoOutput,
    NoSessionId,
    LineTooLong,
    CleanupIncomplete,
}

impl ErrorCode {
    /// Every code, in the order of the Python enum.
    pub const ALL: [ErrorCode; 22] = [
        ErrorCode::BadCwd,
        ErrorCode::InvalidArgs,
        ErrorCode::UnsupportedOption,
        ErrorCode::InvalidPrompt,
        ErrorCode::MissingCli,
        ErrorCode::SpawnFailed,
        ErrorCode::Auth,
        ErrorCode::InvalidModel,
        ErrorCode::ContextOverflow,
        ErrorCode::ServiceError,
        ErrorCode::MaxTurns,
        ErrorCode::Budget,
        ErrorCode::Cancelled,
        ErrorCode::Timeout,
        ErrorCode::IdleTimeout,
        ErrorCode::StdinFailed,
        ErrorCode::ExecutionError,
        ErrorCode::ParserError,
        ErrorCode::NoOutput,
        ErrorCode::NoSessionId,
        ErrorCode::LineTooLong,
        ErrorCode::CleanupIncomplete,
    ];

    /// The wire value, for example `"bad_cwd"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadCwd => "bad_cwd",
            ErrorCode::InvalidArgs => "invalid_args",
            ErrorCode::UnsupportedOption => "unsupported_option",
            ErrorCode::InvalidPrompt => "invalid_prompt",
            ErrorCode::MissingCli => "missing_cli",
            ErrorCode::SpawnFailed => "spawn_failed",
            ErrorCode::Auth => "auth",
            ErrorCode::InvalidModel => "invalid_model",
            ErrorCode::ContextOverflow => "context_overflow",
            ErrorCode::ServiceError => "service_error",
            ErrorCode::MaxTurns => "max_turns",
            ErrorCode::Budget => "budget",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::Timeout => "timeout",
            ErrorCode::IdleTimeout => "idle_timeout",
            ErrorCode::StdinFailed => "stdin_failed",
            ErrorCode::ExecutionError => "execution_error",
            ErrorCode::ParserError => "parser_error",
            ErrorCode::NoOutput => "no_output",
            ErrorCode::NoSessionId => "no_session_id",
            ErrorCode::LineTooLong => "line_too_long",
            ErrorCode::CleanupIncomplete => "cleanup_incomplete",
        }
    }

    /// Parse a wire value. Returns `None` for an unknown value.
    pub fn parse(value: &str) -> Option<ErrorCode> {
        ErrorCode::ALL
            .into_iter()
            .find(|code| code.as_str() == value)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a run ended. `Retryable` means possibly transient, not safe to replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Retryable,
    LimitReached,
    AgentFatal,
    RequestFatal,
    Cancelled,
}

impl Outcome {
    /// The wire value, for example `"agent_fatal"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Retryable => "retryable",
            Outcome::LimitReached => "limit_reached",
            Outcome::AgentFatal => "agent_fatal",
            Outcome::RequestFatal => "request_fatal",
            Outcome::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A code with a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub code: ErrorCode,
    pub message: String,
}

impl Diagnostic {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Diagnostic {
            code,
            message: message.into(),
        }
    }
}

/// Token usage for one invocation. Unknown values are `None`, never zero.
///
/// `input` includes cache reads and writes once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub context_used: Option<i64>,
    pub context_window: Option<i64>,
}

/// Strip whitespace like the Python `str.strip()`. Python also treats U+001C to U+001F as spaces.
pub fn py_strip(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
}

/// One prompt for one driver. `env` overlays the inherited environment.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub driver: String,
    pub prompt: String,
    pub cwd: PathBuf,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub system_prompt: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub timeout_s: Option<f64>,
    pub idle_timeout_s: Option<f64>,
    pub raw_events: bool,
    pub executable: Option<String>,
}

impl Request {
    /// A request with the three required fields and every option unset.
    pub fn new(
        driver: impl Into<String>,
        prompt: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Request {
            driver: driver.into(),
            prompt: prompt.into(),
            cwd: cwd.into(),
            session_id: None,
            model: None,
            reasoning: None,
            system_prompt: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_s: None,
            idle_timeout_s: None,
            raw_events: false,
            executable: None,
        }
    }

    /// Check the two timeouts. Python raises `ValueError` when it builds the request.
    pub fn validate_timeouts(&self) -> Result<(), String> {
        validate_timeout(self.timeout_s, "timeout_s")?;
        validate_timeout(self.idle_timeout_s, "idle_timeout_s")
    }
}

fn validate_timeout(value: Option<f64>, name: &str) -> Result<(), String> {
    match value {
        Some(seconds) if !seconds.is_finite() || seconds <= 0.0 => {
            Err(format!("{name} must be None or a finite positive number"))
        }
        _ => Ok(()),
    }
}

/// The classified result of one run. Python calls this type `Result`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub outcome: Outcome,
    pub text: String,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub duration_s: f64,
    pub num_turns: Option<i64>,
    pub stop_reason: Option<String>,
    pub returncode: Option<i64>,
    pub error: Option<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
}

impl RunResult {
    /// A result with the given outcome and every other field at its default.
    pub fn new(outcome: Outcome) -> Self {
        RunResult {
            outcome,
            text: String::new(),
            session_id: None,
            model: None,
            usage: Usage::default(),
            cost_usd: None,
            duration_s: 0.0,
            num_turns: None,
            stop_reason: None,
            returncode: None,
            error: None,
            warnings: Vec::new(),
        }
    }
}

/// What a driver can do on this machine. `None` means unverified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub available: bool,
    pub executable: Option<PathBuf>,
    pub version: Option<String>,
    pub structured_streaming: Option<bool>,
}

impl Capabilities {
    /// A driver that is not available.
    pub fn unavailable() -> Self {
        Capabilities {
            available: false,
            executable: None,
            version: None,
            structured_streaming: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_round_trip_through_their_wire_values() {
        let wire: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
        assert_eq!(
            wire,
            [
                "bad_cwd",
                "invalid_args",
                "unsupported_option",
                "invalid_prompt",
                "missing_cli",
                "spawn_failed",
                "auth",
                "invalid_model",
                "context_overflow",
                "service_error",
                "max_turns",
                "budget",
                "cancelled",
                "timeout",
                "idle_timeout",
                "stdin_failed",
                "execution_error",
                "parser_error",
                "no_output",
                "no_session_id",
                "line_too_long",
                "cleanup_incomplete",
            ]
        );
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(code.as_str()), Some(code));
        }
        assert_eq!(ErrorCode::parse("anything_else"), None);
    }

    #[test]
    fn outcomes_have_the_python_wire_values() {
        let wire: Vec<&str> = [
            Outcome::Success,
            Outcome::Retryable,
            Outcome::LimitReached,
            Outcome::AgentFatal,
            Outcome::RequestFatal,
            Outcome::Cancelled,
        ]
        .iter()
        .map(|outcome| outcome.as_str())
        .collect();
        assert_eq!(
            wire,
            [
                "success",
                "retryable",
                "limit_reached",
                "agent_fatal",
                "request_fatal",
                "cancelled"
            ]
        );
    }

    #[test]
    fn timeouts_must_be_unset_or_finite_and_positive() {
        let mut request = Request::new("claude", "p", ".");
        assert_eq!(request.validate_timeouts(), Ok(()));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            request.timeout_s = Some(bad);
            assert_eq!(
                request.validate_timeouts(),
                Err("timeout_s must be None or a finite positive number".into())
            );
        }
        request.timeout_s = Some(0.5);
        request.idle_timeout_s = Some(-2.0);
        assert_eq!(
            request.validate_timeouts(),
            Err("idle_timeout_s must be None or a finite positive number".into())
        );
    }

    #[test]
    fn py_strip_removes_the_whitespace_that_python_removes() {
        assert_eq!(py_strip(" \t\n a b \u{1c}\u{a0}\u{85}"), "a b");
        assert_eq!(py_strip("\u{1f}"), "");
        assert_eq!(py_strip("\u{200b}x"), "\u{200b}x");
    }

    #[test]
    fn usage_defaults_to_all_unknown() {
        let usage = Usage::default();
        assert_eq!(
            [
                usage.input,
                usage.output,
                usage.cache_read,
                usage.cache_write,
                usage.context_used,
                usage.context_window
            ],
            [None; 6]
        );
    }
}
