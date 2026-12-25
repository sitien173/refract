//! Port of `server/src/refract/api/mcp/tasks.py`: the `io.modelcontextprotocol/tasks` extension, which lets a `wait`
//! call return a task that the client polls with `tasks/get`.
//!
//! This module holds the task store and its rules. It knows no wire type. `app` turns a [`TaskView`] into the rmcp
//! reply. A task lives 2 hours after its last change. `tasks/cancel` wins over a `tasks/get` that is still reading.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::api::mcp::listing::steps_summary;
use crate::api::mcp::tools::{job_response, ready_wait_job};
use crate::config::inspection::utc_now;
use crate::runtime::Runtime;
use crate::scheduling::waiting::validate_job_ids;

/// The extension ID that a client declares in `_meta`.
pub const EXTENSION: &str = "io.modelcontextprotocol/tasks";
/// The time that a task stays after its last change, in milliseconds.
pub const TTL_MS: u64 = 7_200_000;
/// The time that a client waits between two polls, in milliseconds.
pub const POLL_MS: u64 = 10_000;

/// The state of a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Why a task call failed.
#[derive(Debug, PartialEq, Eq)]
pub enum TaskError {
    /// The task ID is not known or expired. JSON-RPC code -32602, message `Unknown task ID`.
    Unknown,
    /// The database failed. JSON-RPC code -32603.
    Internal(String),
}

/// A copy of a task at one moment, with the fields of its wire form.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskView {
    pub task_id: String,
    pub status: TaskStatus,
    pub created_at: String,
    pub last_updated_at: String,
    pub status_message: Option<String>,
    /// The tool result of a completed task.
    pub result: Option<Map<String, Value>>,
    /// The error of a failed task.
    pub error: Option<Map<String, Value>>,
}

impl TaskView {
    /// The wire fields that every task reply has, in the Python order.
    pub fn fields(&self, result_type: &str) -> Map<String, Value> {
        let mut fields = Map::new();
        fields.insert("resultType".into(), json!(result_type));
        fields.insert("taskId".into(), json!(self.task_id));
        fields.insert("status".into(), json!(self.status.as_str()));
        fields.insert("createdAt".into(), json!(self.created_at));
        fields.insert("lastUpdatedAt".into(), json!(self.last_updated_at));
        fields.insert("ttlMs".into(), json!(TTL_MS));
        fields.insert("pollIntervalMs".into(), json!(POLL_MS));
        fields
    }
}

/// What the interceptor decides for a `tools/call`.
#[derive(Debug, PartialEq)]
pub enum Intercept {
    /// Run the tool as usual.
    Declined,
    /// A job is ready. Answer with this tool text now.
    Complete(String),
    /// Answer with a new task.
    Created(Box<TaskView>),
}

#[derive(Debug)]
struct Task {
    ids: Vec<String>,
    created: String,
    updated: String,
    expires: Instant,
    status: TaskStatus,
    result: Option<Map<String, Value>>,
}

type Shared = Arc<Mutex<Task>>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn now() -> String {
    utc_now().replace("+00:00", "Z")
}

fn lifetime() -> Instant {
    Instant::now() + Duration::from_millis(TTL_MS)
}

fn failure(code: i64, message: &str) -> Map<String, Value> {
    let mut error = Map::new();
    error.insert("code".into(), json!(code));
    error.insert("message".into(), json!(message));
    error.insert("data".into(), Value::Null);
    error
}

/// Compact JSON with only ASCII characters, as Python `json.dumps(value, separators=(",", ":"))`.
pub fn ascii_json(value: &Value) -> String {
    ascii_escape(&serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned()))
}

/// `text` with each non-ASCII character as a `\\uXXXX` escape, as Python `ensure_ascii`. Only JSON text applies.
pub fn ascii_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() {
            out.push(character);
        } else {
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

fn view(task_id: &str, task: &Task, message: Option<String>) -> TaskView {
    let (result, error) = match task.status {
        TaskStatus::Completed => (task.result.clone(), None),
        TaskStatus::Failed => (None, task.result.clone()),
        _ => (None, None),
    };
    TaskView {
        task_id: task_id.to_owned(),
        status: task.status,
        created_at: task.created.clone(),
        last_updated_at: task.updated.clone(),
        status_message: message,
        result,
        error,
    }
}

/// The result of a completed wait, as the Python `tasks/get` and the ready `tools/call` carry it.
fn complete_result(text: &str, is_error: Option<bool>) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("resultType".into(), json!("complete"));
    result.insert("content".into(), json!([{"type": "text", "text": text}]));
    result.insert(
        "structuredContent".into(),
        serde_json::from_str(text).unwrap_or(Value::Null),
    );
    if let Some(is_error) = is_error {
        result.insert("isError".into(), json!(is_error));
    }
    result
}

/// The wait arguments that a task can serve: `(job_ids)`, or None when the call needs the normal path.
fn eligible(args: &Map<String, Value>) -> Option<Vec<String>> {
    if args
        .keys()
        .any(|key| key != "job_ids" && key != "timeout_s")
    {
        return None;
    }
    let ids: Vec<String> = args
        .get("job_ids")?
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    let timeout = match args.get("timeout_s") {
        None => 3600,
        Some(value) => value.as_i64()?,
    };
    if !(timeout > 0 && timeout <= 3600) {
        return None;
    }
    validate_job_ids(&ids).ok()
}

/// A test pause: the stage, the `reached` signal, and the `resume` signal.
#[cfg(test)]
type PausePoint = (
    &'static str,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
);

/// The task store of one daemon.
#[derive(Default)]
pub struct WaitTasks {
    tasks: Mutex<HashMap<String, Shared>>,
    /// A test stops one `get` at a stage: it signals `reached` and waits for `resume`.
    #[cfg(test)]
    pause: Mutex<Option<PausePoint>>,
}

impl WaitTasks {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(map: &mut HashMap<String, Shared>) {
        let now = Instant::now();
        map.retain(|_, task| locked(task).expires > now);
    }

    fn find(&self, task_id: &str) -> Result<Shared, TaskError> {
        let mut map = locked(&self.tasks);
        Self::prune(&mut map);
        map.get(task_id).cloned().ok_or(TaskError::Unknown)
    }

    /// Decide a `tools/call`. `declared` is true when the request `_meta` names the tasks extension.
    pub async fn intercept(
        &self,
        runtime: &Runtime,
        name: &str,
        args: &Map<String, Value>,
        declared: bool,
    ) -> Intercept {
        if name != "wait" || !declared {
            return Intercept::Declined;
        }
        let Some(ids) = eligible(args) else {
            return Intercept::Declined;
        };
        let Ok(snapshot) = runtime.database.wait_snapshot(&ids).await else {
            return Intercept::Declined;
        };
        if snapshot.iter().any(|(job, _)| job.is_none()) {
            return Intercept::Declined;
        }
        if let Some(ready) = ready_wait_job(&snapshot) {
            return match job_response(runtime, ready, true, true).await {
                Ok(text) => Intercept::Complete(text),
                Err(_) => Intercept::Declined,
            };
        }
        let mut map = locked(&self.tasks);
        Self::prune(&mut map);
        let task_id = format!("wait-{}", uuid::Uuid::new_v4().simple());
        let stamp = now();
        let task = Task {
            ids,
            created: stamp.clone(),
            updated: stamp,
            expires: lifetime(),
            status: TaskStatus::Working,
            result: None,
        };
        let created = view(&task_id, &task, None);
        map.insert(task_id, Arc::new(Mutex::new(task)));
        Intercept::Created(Box::new(created))
    }

    #[cfg(test)]
    async fn pause_point(&self, stage: &str) {
        let hook = {
            let mut guard = locked(&self.pause);
            match guard.as_ref() {
                Some((wanted, _, _)) if *wanted == stage => guard.take(),
                _ => None,
            }
        };
        if let Some((_, reached, resume)) = hook {
            reached.notify_one();
            resume.notified().await;
        }
    }

    /// Evaluate a task now. A working task settles when a job is ready or unknown.
    pub async fn get(&self, runtime: &Runtime, task_id: &str) -> Result<TaskView, TaskError> {
        let task = self.find(task_id)?;
        let (status, ids) = {
            let guard = locked(&task);
            (guard.status, guard.ids.clone())
        };
        let mut message = None;
        if status == TaskStatus::Working {
            let snapshot = runtime
                .database
                .wait_snapshot(&ids)
                .await
                .map_err(|error| TaskError::Internal(error.to_string()))?;
            #[cfg(test)]
            self.pause_point("snapshot").await;
            if locked(&task).status != TaskStatus::Working {
                return Ok(view(task_id, &locked(&task), None));
            }
            if snapshot.iter().any(|(job, _)| job.is_none()) {
                let mut guard = locked(&task);
                guard.status = TaskStatus::Failed;
                guard.result = Some(failure(-32602, "Unknown job ID"));
            } else if let Some(ready) = ready_wait_job(&snapshot) {
                let rendered = job_response(runtime, ready, true, true).await;
                #[cfg(test)]
                self.pause_point("render").await;
                let mut guard = locked(&task);
                if guard.status != TaskStatus::Working {
                    return Ok(view(task_id, &guard, None));
                }
                match rendered {
                    Ok(text) => {
                        guard.result = Some(complete_result(&text, Some(false)));
                        guard.status = TaskStatus::Completed;
                    }
                    Err(error) => {
                        tracing::error!(
                            event = "mcp.task_failed",
                            error_type = error.kind(),
                            "Failed to render MCP task result"
                        );
                        guard.result = Some(failure(-32603, "Failed to render task result"));
                        guard.status = TaskStatus::Failed;
                    }
                }
            } else if let Some(job) = snapshot.first().and_then(|(job, _)| job.as_ref()) {
                let attempts = runtime
                    .database
                    .job_attempts(&job.id)
                    .await
                    .map_err(|error| TaskError::Internal(error.to_string()))?;
                let guard = locked(&task);
                if guard.status != TaskStatus::Working {
                    return Ok(view(task_id, &guard, None));
                }
                let summary = attempts
                    .last()
                    .map(|row| steps_summary(row.get("steps").and_then(Value::as_str)));
                message = Some(format!(
                    "{}: {}",
                    job.state.as_str(),
                    ascii_json(&summary.unwrap_or(Value::Null))
                ));
            }
            let mut guard = locked(&task);
            if guard.status != TaskStatus::Working {
                guard.updated = now();
                guard.expires = lifetime();
            }
        }
        let guard = locked(&task);
        Ok(view(task_id, &guard, message))
    }

    /// Cancel a working task. A task in another state stays as it is.
    pub fn cancel(&self, task_id: &str) -> Result<TaskView, TaskError> {
        let task = self.find(task_id)?;
        let mut guard = locked(&task);
        if guard.status == TaskStatus::Working {
            guard.status = TaskStatus::Cancelled;
            guard.updated = now();
            guard.expires = lifetime();
        }
        Ok(view(task_id, &guard, None))
    }

    /// The task now, without a poll, or None when it is unknown or expired.
    pub fn snapshot(&self, task_id: &str) -> Option<TaskView> {
        let task = self.find(task_id).ok()?;
        let guard = locked(&task);
        Some(view(task_id, &guard, None))
    }

    /// Acknowledge `tasks/update`. A task of this server takes no input.
    pub fn update(&self, task_id: &str) -> Result<(), TaskError> {
        self.find(task_id).map(|_| ())
    }

    /// The number of stored tasks, for a test.
    #[cfg(test)]
    fn len(&self) -> usize {
        locked(&self.tasks).len()
    }

    /// Add a task that expires at `expires`, for a test.
    #[cfg(test)]
    fn insert_for_test(&self, task_id: &str, ids: &[&str], expires: Instant) {
        let stamp = now();
        locked(&self.tasks).insert(
            task_id.to_owned(),
            Arc::new(Mutex::new(Task {
                ids: ids.iter().map(|id| (*id).to_owned()).collect(),
                created: stamp.clone(),
                updated: stamp,
                expires,
                status: TaskStatus::Working,
                result: None,
            })),
        );
    }

    /// Stop the next `get` at `stage` (`snapshot` or `render`). The returned notifies are `reached` and `resume`.
    #[cfg(test)]
    fn pause_at(
        &self,
        stage: &'static str,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let (reached, resume) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *locked(&self.pause) = Some((stage, reached.clone(), resume.clone()));
        (reached, resume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::drivers::{DriverOutcome, DriverResult};
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// A harness with a running job.
    async fn running() -> (Harness, Arc<ClosureDrivers>, String) {
        let drivers = ClosureDrivers::blocking();
        let harness = Harness::start(drivers.clone()).await;
        let job_id = harness.submit("work").await;
        drivers.wait_calls(1).await;
        (harness, drivers, job_id)
    }

    #[tokio::test]
    async fn a_running_wait_with_the_extension_becomes_a_working_task() {
        let (harness, _drivers, job_id) = running().await;
        let tasks = WaitTasks::new();
        let wait = args(json!({"job_ids": [job_id], "timeout_s": 5}));
        let Intercept::Created(created) =
            tasks.intercept(&harness.runtime, "wait", &wait, true).await
        else {
            panic!("a task was expected");
        };
        assert!(created.task_id.starts_with("wait-") && created.task_id.len() == 5 + 32);
        assert_eq!(created.status, TaskStatus::Working);
        assert_eq!(created.created_at, created.last_updated_at);
        assert!(created.created_at.ends_with('Z'), "{}", created.created_at);
        let fields = created.fields("task");
        assert_eq!(fields["ttlMs"], json!(7_200_000));
        assert_eq!(fields["pollIntervalMs"], json!(10_000));
        assert_eq!(fields["resultType"], json!("task"));
        let pending = tasks.get(&harness.runtime, &created.task_id).await.unwrap();
        assert_eq!(pending.status, TaskStatus::Working);
        let message = pending.status_message.unwrap();
        assert!(message.starts_with("running: "), "{message}");
    }

    #[tokio::test]
    async fn a_call_that_cannot_be_a_task_is_declined() {
        let (harness, _drivers, job_id) = running().await;
        let tasks = WaitTasks::new();
        let runtime = &harness.runtime;
        let cases = [
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "timeout_s": 5}),
                false,
            ),
            (
                "submit",
                json!({"job_ids": [job_id.clone()], "timeout_s": 5}),
                true,
            ),
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "timeout_s": 0}),
                true,
            ),
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "timeout_s": 3601}),
                true,
            ),
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "timeout_s": 5.0}),
                true,
            ),
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "timeout_s": true}),
                true,
            ),
            (
                "wait",
                json!({"job_ids": [job_id.clone()], "extra": 1}),
                true,
            ),
            ("wait", json!({"job_ids": [7]}), true),
            ("wait", json!({"job_ids": []}), true),
            (
                "wait",
                json!({"job_ids": [job_id.clone(), job_id.clone()]}),
                true,
            ),
            ("wait", json!({"job_ids": ["missing"]}), true),
            ("wait", json!({"job_ids": [""], "timeout_s": 0}), true),
        ];
        for (name, arguments, declared) in cases {
            let outcome = tasks
                .intercept(runtime, name, &args(arguments.clone()), declared)
                .await;
            assert_eq!(
                outcome,
                Intercept::Declined,
                "{name} {arguments} {declared}"
            );
        }
        assert_eq!(tasks.len(), 0);
    }

    #[tokio::test]
    async fn a_ready_job_answers_at_once_and_a_task_completes_with_the_same_text() {
        let (harness, _drivers, job_id) = running().await;
        let tasks = WaitTasks::new();
        let wait = args(json!({"job_ids": [job_id.clone()], "timeout_s": 5}));
        let Intercept::Created(created) =
            tasks.intercept(&harness.runtime, "wait", &wait, true).await
        else {
            panic!("a task was expected");
        };
        harness.runtime.cancel_job(&job_id).await.unwrap();
        harness.finish(&job_id).await;
        let done = tasks.get(&harness.runtime, &created.task_id).await.unwrap();
        assert_eq!(done.status, TaskStatus::Completed);
        let result = done.result.clone().unwrap();
        assert_eq!(result["resultType"], json!("complete"));
        assert_eq!(result["isError"], json!(false));
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            result["structuredContent"],
            serde_json::from_str::<Value>(text).unwrap()
        );
        assert!(done.error.is_none());
        let Intercept::Complete(now) = tasks.intercept(&harness.runtime, "wait", &wait, true).await
        else {
            panic!("a ready job answers at once");
        };
        assert_eq!(now, text);
        let again = tasks.get(&harness.runtime, &created.task_id).await.unwrap();
        assert_eq!(again.last_updated_at, done.last_updated_at);
    }

    #[tokio::test]
    async fn an_unknown_job_fails_the_task_with_32602() {
        let harness = Harness::start(ClosureDrivers::succeeding()).await;
        let tasks = WaitTasks::new();
        tasks.insert_for_test("ghost", &["no-such-job"], lifetime());
        let failed = tasks.get(&harness.runtime, "ghost").await.unwrap();
        assert_eq!(failed.status, TaskStatus::Failed);
        assert_eq!(failed.error.unwrap(), failure(-32602, "Unknown job ID"));
        assert!(failed.result.is_none());
    }

    #[tokio::test]
    async fn a_render_failure_fails_the_task_with_32603_and_hides_the_cause() {
        let drivers = ClosureDrivers::new(|_| {
            Box::pin(async {
                DriverResult::new(
                    DriverOutcome::Success,
                    "s",
                    "long output ".repeat(5000),
                    "",
                    "",
                )
            })
        });
        let harness = Harness::start(drivers).await;
        let job_id = harness.submit("work").await;
        harness.finish(&job_id).await;
        // A file in place of the results directory makes the full result impossible to store.
        let results = harness.runtime.database.results_dir().to_path_buf();
        let _ = std::fs::remove_dir_all(&results);
        std::fs::write(&results, "not a directory").unwrap();
        let tasks = WaitTasks::new();
        tasks.insert_for_test("render", &[&job_id], lifetime());
        let failed = tasks.get(&harness.runtime, "render").await.unwrap();
        assert_eq!(failed.status, TaskStatus::Failed);
        assert_eq!(
            failed.error.unwrap(),
            failure(-32603, "Failed to render task result")
        );
    }

    #[tokio::test]
    async fn cancel_wins_over_a_get_that_is_still_reading() {
        for stage in ["snapshot", "render"] {
            let (harness, _drivers, job_id) = running().await;
            if stage == "render" {
                harness.runtime.cancel_job(&job_id).await.unwrap();
                harness.finish(&job_id).await;
            }
            let tasks = Arc::new(WaitTasks::new());
            tasks.insert_for_test("task", &[&job_id], lifetime());
            let (reached, resume) = tasks.pause_at(stage);
            let runtime = harness.runtime.clone();
            let reading = tokio::spawn({
                let tasks = tasks.clone();
                async move { tasks.get(&runtime, "task").await }
            });
            reached.notified().await;
            let cancelled = tasks.cancel("task").unwrap();
            assert_eq!(cancelled.status, TaskStatus::Cancelled);
            resume.notify_one();
            let result = reading.await.unwrap().unwrap();
            assert_eq!(result.status, TaskStatus::Cancelled, "{stage}");
            assert!(result.result.is_none() && result.error.is_none(), "{stage}");
            let later = tasks.get(&harness.runtime, "task").await.unwrap();
            assert_eq!(later.status, TaskStatus::Cancelled, "{stage}");
        }
    }

    #[test]
    fn cancel_and_update_answer_for_known_tasks_only() {
        let tasks = WaitTasks::new();
        tasks.insert_for_test("task", &["job"], lifetime());
        assert_eq!(tasks.update("task"), Ok(()));
        assert_eq!(tasks.update("missing"), Err(TaskError::Unknown));
        assert_eq!(tasks.cancel("missing").unwrap_err(), TaskError::Unknown);
        let first = tasks.cancel("task").unwrap();
        assert_eq!(first.status, TaskStatus::Cancelled);
        let second = tasks.cancel("task").unwrap();
        assert_eq!(second, first);
        assert_eq!(
            tasks.snapshot("task").unwrap().status,
            TaskStatus::Cancelled
        );
        assert!(tasks.snapshot("missing").is_none());
    }

    #[test]
    fn abandoned_and_finished_tasks_expire() {
        let tasks = WaitTasks::new();
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        tasks.insert_for_test("working", &["job"], past);
        tasks.insert_for_test("retained", &["job"], lifetime());
        tasks.insert_for_test("finished", &["job"], past);
        assert_eq!(tasks.len(), 3);
        assert!(tasks.find("retained").is_ok());
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks.find("working").unwrap_err(), TaskError::Unknown);
        assert_eq!(tasks.find("finished").unwrap_err(), TaskError::Unknown);
    }

    #[test]
    fn the_status_message_text_is_ascii_json_as_python() {
        assert_eq!(ascii_json(&Value::Null), "null");
        let slash = '\\';
        let current = format!(
            "Zw{}i {}",
            char::from_u32(0xe4).unwrap(),
            char::from_u32(0x1F600).unwrap()
        );
        assert_eq!(
            ascii_json(&json!({"done": 1, "total": 2, "current": current})),
            format!(
                "{{\"done\":1,\"total\":2,\"current\":\"Zw{slash}u00e4i {slash}ud83d{slash}ude00\"}}"
            )
        );
    }
}
