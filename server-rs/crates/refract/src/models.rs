//! Port of `server/src/refract/models.py`: the public structured models of the Refract daemon.

use std::fmt;
use std::str::FromStr;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The next action that `ApiError` uses when the caller gives none.
pub const DEFAULT_NEXT_ACTION: &str = "Retry once, then report the request ID.";
/// The message of the `unknown_job` error.
pub const UNKNOWN_JOB_MESSAGE: &str = "Job does not exist.";
/// The next action of the `unknown_job` error.
pub const LIST_JOB_ID_ACTION: &str = "Call list for the project and use a listed job ID.";

/// The failure kinds that a job result can carry.
pub const FAILURE_KINDS: [&str; 6] = [
    "cancelled",
    "circuit_open",
    "context_overflow",
    "request_fatal",
    "target_fatal",
    "transient",
];

/// The error of a value that is not a known enum name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownName {
    /// The kind of value that was expected.
    pub kind: &'static str,
    /// The text that was given.
    pub value: String,
}

impl fmt::Display for UnknownName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown {} {:?}", self.kind, self.value)
    }
}

impl std::error::Error for UnknownName {}

macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        $name:ident, $kind:literal, [$($variant:ident => $text:literal),+ $(,)?]
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(
                #[serde(rename = $text)]
                $variant,
            )+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The wire name of the variant.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = UnknownName;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                match text {
                    $($text => Ok($name::$variant),)+
                    _ => Err(UnknownName { kind: $kind, value: text.to_owned() }),
                }
            }
        }
    };
}

string_enum!(
    /// The state of a job.
    JobState, "job state",
    [
        Queued => "queued",
        Running => "running",
        Succeeded => "succeeded",
        Failed => "failed",
        Cancelled => "cancelled",
        Interrupted => "interrupted",
    ]
);

impl JobState {
    /// True when no further transition can happen.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled | JobState::Interrupted
        )
    }
}

/// The states from which a job never moves.
pub const TERMINAL_STATES: [JobState; 4] = [
    JobState::Succeeded,
    JobState::Failed,
    JobState::Cancelled,
    JobState::Interrupted,
];

string_enum!(
    /// The API error codes.
    ErrorCode, "error code",
    [
        UnknownProject => "unknown_project",
        InvalidPath => "invalid_path",
        UnknownJob => "unknown_job",
        UnknownProfile => "unknown_profile",
        InvalidState => "invalid_state",
        ConfigInvalid => "config_invalid",
        DaemonStopping => "daemon_stopping",
        InvalidRequest => "invalid_request",
        ResponseTooLarge => "response_too_large",
        InternalError => "internal_error",
        TargetsUnavailable => "targets_unavailable",
        CsrfRejected => "csrf_rejected",
        Forbidden => "forbidden",
        Unauthorized => "unauthorized",
        Conflict => "conflict",
        InvalidArgs => "invalid_args",
        NotFound => "not_found",
        RuntimeUnavailable => "runtime_unavailable",
        ShutdownUnavailable => "shutdown_unavailable",
        UnsupportedMediaType => "unsupported_media_type",
        AgentUnrouted => "agent_unrouted",
        CheckpointTooLarge => "checkpoint_too_large",
    ]
);

string_enum!(
    /// The circuit breaker state of a target.
    BreakerState, "breaker state",
    [Closed => "closed", Open => "open", HalfOpen => "half_open"]
);

string_enum!(
    /// The state of the daemon.
    DaemonStatus, "daemon status",
    [Running => "running", Stopping => "stopping"]
);

/// An error with an API code and the next action for the caller. It ports `OrchestrationError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    /// The stable error code.
    pub code: ErrorCode,
    /// The message for the caller.
    pub message: String,
    /// The action that the caller takes next.
    pub next_action: String,
    /// Seconds after which a retry can work, when the error is temporary.
    pub retry_after_s: Option<u64>,
}

impl ApiError {
    /// An error with the given code and the default next action.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            next_action: DEFAULT_NEXT_ACTION.to_owned(),
            retry_after_s: None,
        }
    }

    /// The same error with another next action.
    #[must_use]
    pub fn with_next_action(mut self, next_action: impl Into<String>) -> Self {
        self.next_action = next_action.into();
        self
    }

    /// The same error with a retry delay.
    #[must_use]
    pub fn with_retry_after(mut self, seconds: u64) -> Self {
        self.retry_after_s = Some(seconds);
        self
    }

    /// The default `internal_error` error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InternalError, message)
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

/// A project that the daemon knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectView {
    pub id: String,
    pub root: String,
    pub created_at: String,
}

/// The outcome of a job.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobResult {
    pub text: String,
    pub error: String,
    pub failure_kind: Option<String>,
    pub model: Option<String>,
    pub duration_ms: Option<i64>,
    pub tokens: Option<IndexMap<String, Option<i64>>>,
    pub next_target: Option<String>,
}

/// Latest global configuration load evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigHealth {
    pub attempted_at: String,
    pub successful_at: String,
    pub source_path: String,
    pub modification_time: String,
    pub revision: String,
    pub valid: bool,
    pub latest_error: String,
    pub last_known_good_revision: String,
}

impl ConfigHealth {
    /// The latest load error, which is empty after a good load.
    pub fn last_error(&self) -> &str {
        &self.latest_error
    }
}

/// A job as the API returns it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobView {
    pub id: String,
    pub project_id: String,
    pub agent: String,
    pub profile: String,
    pub state: JobState,
    pub session: String,
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub from_job: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub result: JobResult,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub board_id: Option<String>,
    #[serde(default)]
    pub phase: Option<i64>,
}

/// A job in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSummary {
    pub id: String,
    pub project: String,
    pub agent: String,
    pub profile: String,
    pub target_id: String,
    pub session: String,
    pub state: JobState,
    #[serde(default)]
    pub from_job: String,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub phase: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// A target and its health.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetView {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub backend: String,
    pub max_concurrency: i64,
    pub active: i64,
    pub healthy: bool,
    #[serde(default)]
    pub circuit_open_until: String,
    pub breaker_state: BreakerState,
    pub cooldown_s: i64,
    pub probing: bool,
}

/// The answer to a submit call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionResult {
    pub job_id: String,
    pub state: JobState,
}

/// The answer to an action on a job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResult {
    pub success: bool,
    pub job_id: String,
    pub state: JobState,
    #[serde(default)]
    pub error: String,
}

/// The status of the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusResult {
    pub status: DaemonStatus,
    pub workers: i64,
    pub active_jobs: i64,
    pub queued_jobs: i64,
}

/// The stable, non-sensitive dashboard error envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardError {
    pub error: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub unchanged: String,
    #[serde(default)]
    pub recovery: String,
}

/// The dashboard overview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardOverview {
    pub daemon: DaemonStatusResult,
    pub configuration: ConfigHealth,
    pub projects: i64,
    pub unhealthy_targets: i64,
}

/// A job as the dashboard shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardJob {
    pub id: String,
    pub project_id: String,
    pub agent: String,
    pub profile: String,
    #[serde(default)]
    pub prompt: String,
    pub state: JobState,
    pub session: String,
    #[serde(default)]
    pub target_id: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub result: JobResult,
    #[serde(default)]
    pub execution_plan: Map<String, Value>,
    #[serde(default)]
    pub suspect: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON text that the Python models give with `model_dump(mode="json")`, written once from Python.
    fn check<T>(value: &T, expected: &str)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
    {
        assert_eq!(serde_json::to_string(value).unwrap(), expected);
        let back: T = serde_json::from_str(expected).unwrap();
        assert_eq!(&back, value);
    }

    fn text(value: &str) -> String {
        value.to_owned()
    }

    const EMPTY_RESULT: &str = r#"{"text":"","error":"","failure_kind":null,"model":null,"duration_ms":null,"tokens":null,"next_target":null}"#;
    const EMPTY_HEALTH: &str = r#"{"attempted_at":"","successful_at":"","source_path":"","modification_time":"","revision":"","valid":false,"latest_error":"","last_known_good_revision":""}"#;

    #[test]
    fn job_states_and_error_codes_match_the_python_literals() {
        let states: Vec<&str> = JobState::ALL.iter().map(|state| state.as_str()).collect();
        assert_eq!(
            states,
            [
                "queued",
                "running",
                "succeeded",
                "failed",
                "cancelled",
                "interrupted"
            ]
        );
        let terminal: Vec<&str> = TERMINAL_STATES.iter().map(|state| state.as_str()).collect();
        assert_eq!(
            terminal,
            ["succeeded", "failed", "cancelled", "interrupted"]
        );
        assert!(TERMINAL_STATES.iter().all(|state| state.is_terminal()));
        assert!(!JobState::Queued.is_terminal() && !JobState::Running.is_terminal());
        let codes: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
        assert_eq!(
            codes,
            [
                "unknown_project",
                "invalid_path",
                "unknown_job",
                "unknown_profile",
                "invalid_state",
                "config_invalid",
                "daemon_stopping",
                "invalid_request",
                "response_too_large",
                "internal_error",
                "targets_unavailable",
                "csrf_rejected",
                "forbidden",
                "unauthorized",
                "conflict",
                "invalid_args",
                "not_found",
                "runtime_unavailable",
                "shutdown_unavailable",
                "unsupported_media_type",
                "agent_unrouted",
                "checkpoint_too_large",
            ]
        );
        for code in ErrorCode::ALL {
            assert_eq!(code.as_str().parse::<ErrorCode>().unwrap(), *code);
        }
        assert_eq!(
            "nope".parse::<ErrorCode>().unwrap_err().to_string(),
            "unknown error code \"nope\""
        );
        assert_eq!(
            FAILURE_KINDS,
            [
                "cancelled",
                "circuit_open",
                "context_overflow",
                "request_fatal",
                "target_fatal",
                "transient"
            ]
        );
    }

    #[test]
    fn api_error_defaults_match_orchestration_error() {
        let error = ApiError::new(ErrorCode::InternalError, "boom");
        assert_eq!(error.next_action, "Retry once, then report the request ID.");
        assert_eq!(error.retry_after_s, None);
        assert_eq!(error.to_string(), "boom");
        let tuned = ApiError::new(ErrorCode::TargetsUnavailable, "wait")
            .with_next_action("Retry.")
            .with_retry_after(7);
        assert_eq!(
            (tuned.code, tuned.next_action.as_str(), tuned.retry_after_s),
            (ErrorCode::TargetsUnavailable, "Retry.", Some(7))
        );
        assert_eq!(ApiError::internal("x").code, ErrorCode::InternalError);
    }

    #[test]
    fn models_serialize_like_the_python_models() {
        check(
            &ProjectView {
                id: text("p1"),
                root: text("/r"),
                created_at: text("2026-01-01T00:00:00+00:00"),
            },
            r#"{"id":"p1","root":"/r","created_at":"2026-01-01T00:00:00+00:00"}"#,
        );
        check(&JobResult::default(), EMPTY_RESULT);
        let tokens: IndexMap<String, Option<i64>> =
            [(text("input"), Some(1)), (text("output"), None)]
                .into_iter()
                .collect();
        check(
            &JobResult {
                text: text("t"),
                error: text("e"),
                failure_kind: Some(text("transient")),
                model: Some(text("m")),
                duration_ms: Some(5),
                tokens: Some(tokens),
                next_target: Some(text("x")),
            },
            r#"{"text":"t","error":"e","failure_kind":"transient","model":"m","duration_ms":5,"tokens":{"input":1,"output":null},"next_target":"x"}"#,
        );
        check(&ConfigHealth::default(), EMPTY_HEALTH);
        assert_eq!(ConfigHealth::default().last_error(), "");
    }

    #[test]
    fn job_models_serialize_like_the_python_models() {
        let queued = JobView {
            id: text("j"),
            project_id: text("p"),
            agent: text("worker"),
            profile: text("balanced"),
            state: JobState::Queued,
            session: text("s"),
            target_id: text(""),
            from_job: text(""),
            created_at: text("a"),
            updated_at: text("b"),
            result: JobResult::default(),
            reasoning: text(""),
            board_id: None,
            phase: None,
        };
        check(
            &queued,
            &format!(
                r#"{{"id":"j","project_id":"p","agent":"worker","profile":"balanced","state":"queued","session":"s","target_id":"","from_job":"","created_at":"a","updated_at":"b","result":{EMPTY_RESULT},"reasoning":"","board_id":null,"phase":null}}"#
            ),
        );
        let full = JobView {
            state: JobState::Running,
            target_id: text("t"),
            from_job: text("f"),
            reasoning: text("high"),
            board_id: Some(text("bd")),
            phase: Some(3),
            ..queued
        };
        check(
            &full,
            &format!(
                r#"{{"id":"j","project_id":"p","agent":"worker","profile":"balanced","state":"running","session":"s","target_id":"t","from_job":"f","created_at":"a","updated_at":"b","result":{EMPTY_RESULT},"reasoning":"high","board_id":"bd","phase":3}}"#
            ),
        );
        check(
            &JobSummary {
                id: text("j"),
                project: text("p"),
                agent: text("a"),
                profile: text("pr"),
                target_id: text("t"),
                session: text("s"),
                state: JobState::Failed,
                from_job: text(""),
                reasoning: text(""),
                phase: None,
                created_at: text("a"),
                updated_at: text("b"),
            },
            r#"{"id":"j","project":"p","agent":"a","profile":"pr","target_id":"t","session":"s","state":"failed","from_job":"","reasoning":"","phase":null,"created_at":"a","updated_at":"b"}"#,
        );
        check(
            &SubmissionResult {
                job_id: text("j"),
                state: JobState::Queued,
            },
            r#"{"job_id":"j","state":"queued"}"#,
        );
        check(
            &ActionResult {
                success: true,
                job_id: text("j"),
                state: JobState::Cancelled,
                error: text(""),
            },
            r#"{"success":true,"job_id":"j","state":"cancelled","error":""}"#,
        );
    }

    #[test]
    fn target_and_dashboard_models_serialize_like_the_python_models() {
        check(
            &TargetView {
                id: text("t"),
                model: text("m"),
                backend: text(""),
                max_concurrency: 2,
                active: 1,
                healthy: true,
                circuit_open_until: text(""),
                breaker_state: BreakerState::HalfOpen,
                cooldown_s: 60,
                probing: false,
            },
            r#"{"id":"t","model":"m","backend":"","max_concurrency":2,"active":1,"healthy":true,"circuit_open_until":"","breaker_state":"half_open","cooldown_s":60,"probing":false}"#,
        );
        check(
            &DaemonStatusResult {
                status: DaemonStatus::Stopping,
                workers: 1,
                active_jobs: 2,
                queued_jobs: 3,
            },
            r#"{"status":"stopping","workers":1,"active_jobs":2,"queued_jobs":3}"#,
        );
        check(
            &DashboardError {
                error: text("bad"),
                code: text(""),
                unchanged: text(""),
                recovery: text(""),
            },
            r#"{"error":"bad","code":"","unchanged":"","recovery":""}"#,
        );
        let health = ConfigHealth {
            valid: true,
            ..ConfigHealth::default()
        };
        check(
            &DashboardOverview {
                daemon: DaemonStatusResult {
                    status: DaemonStatus::Running,
                    workers: 1,
                    active_jobs: 0,
                    queued_jobs: 0,
                },
                configuration: health,
                projects: 2,
                unhealthy_targets: 0,
            },
            &format!(
                r#"{{"daemon":{{"status":"running","workers":1,"active_jobs":0,"queued_jobs":0}},"configuration":{},"projects":2,"unhealthy_targets":0}}"#,
                EMPTY_HEALTH.replace("\"valid\":false", "\"valid\":true")
            ),
        );
        let plan: Map<String, Value> = serde_json::from_str(r#"{"z":1,"a":[1,2]}"#).unwrap();
        check(
            &DashboardJob {
                id: text("j"),
                project_id: text("p"),
                agent: text("a"),
                profile: text("pr"),
                prompt: text(""),
                state: JobState::Succeeded,
                session: text("s"),
                target_id: text(""),
                created_at: text("a"),
                updated_at: text("b"),
                result: JobResult::default(),
                execution_plan: plan,
                suspect: true,
            },
            &format!(
                r#"{{"id":"j","project_id":"p","agent":"a","profile":"pr","prompt":"","state":"succeeded","session":"s","target_id":"","created_at":"a","updated_at":"b","result":{EMPTY_RESULT},"execution_plan":{{"z":1,"a":[1,2]}},"suspect":true}}"#
            ),
        );
    }

    #[test]
    fn missing_optional_fields_take_the_python_defaults() {
        let job: JobSummary = serde_json::from_str(
            r#"{"id":"j","project":"p","agent":"a","profile":"pr","target_id":"t","session":"s","state":"failed","created_at":"a","updated_at":"b"}"#,
        )
        .unwrap();
        assert_eq!(
            (job.from_job.as_str(), job.reasoning.as_str(), job.phase),
            ("", "", None)
        );
        assert!(serde_json::from_str::<JobSummary>(r#"{"id":"j"}"#).is_err());
        assert!(
            serde_json::from_str::<SubmissionResult>(r#"{"job_id":"j","state":"bogus"}"#).is_err()
        );
    }
}
