//! One driver invocation. Stream events feed the telemetry
//! counters and the stream log. Text and thinking deltas are batched into rows.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use refract_agent_cli::transport::{BoxFuture, CancelToken, SpawnCallback};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::config::TargetConfig;
use crate::logging_setup::redact_text;
use crate::runner::drivers::{
    AttemptRequest, DriverOutcome, DriverResult, Drivers, EventHandler, ExecuteHooks,
    STREAM_TEXT_CAP,
};
use crate::runner::tokens::{CONSUMPTION_KEYS, TokenCounters, counters_from};
use crate::store::Database;

const THINKING_FLUSH_S: f64 = 1.0;
const TEXT_FLUSH: Duration = Duration::from_millis(150);

/// The seconds of a monotonic clock.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

fn monotonic_clock() -> Clock {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

/// The arguments of one invocation. They are the keyword arguments of Python `_run_target_invocation`.
#[derive(Clone)]
pub struct InvocationParams {
    pub job_id: String,
    pub attempt: i64,
    pub target: TargetConfig,
    pub prompt: String,
    pub session_id: String,
    pub cwd: PathBuf,
    pub timeout_s: u64,
    pub cancel: CancelToken,
    /// True when the backend streams structured events. Without it no event reaches the log or the counters.
    pub supports_streaming: bool,
    pub env: BTreeMap<String, String>,
    pub instructions: String,
    pub run_dir: Option<PathBuf>,
    pub reasoning: Option<String>,
}

impl InvocationParams {
    /// Parameters with the required fields. Every option is unset.
    pub fn new(
        job_id: impl Into<String>,
        attempt: i64,
        target: TargetConfig,
        prompt: impl Into<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            attempt,
            target,
            prompt: prompt.into(),
            session_id: String::new(),
            cwd: cwd.into(),
            timeout_s: 0,
            cancel: CancelToken::new(),
            supports_streaming: false,
            env: BTreeMap::new(),
            instructions: String::new(),
            run_dir: None,
            reasoning: None,
        }
    }
}

#[derive(Default)]
struct Block {
    entity: Option<String>,
    held: usize,
    stored: usize,
    overflow: bool,
    done: bool,
    flushed_at: f64,
}

#[derive(Default)]
struct TextBlock {
    entity: Option<String>,
    active: bool,
    flushed_at: f64,
    timer: Option<JoinHandle<()>>,
}

/// The batching state. The mutex around it is the order lock of Python: it serializes the stream writes, so a
/// deadline flush cannot interleave with a consumed event.
#[derive(Default)]
struct State {
    thinking: Vec<String>,
    block: Block,
    text_parts: Vec<String>,
    text_block: TextBlock,
    consumed_tool_activity: bool,
    streamed_consumption: bool,
}

struct Shared {
    database: Arc<Database>,
    job_id: String,
    attempt: i64,
    target: TargetConfig,
    attempt_tokens: Arc<StdMutex<Vec<TokenCounters>>>,
    clock: Clock,
    text_flush: Duration,
    state: Mutex<State>,
}

fn text_of(event: &Value, key: &str) -> Option<String> {
    event.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn kind_is(event: &Value, kind: &str) -> bool {
    event.get("kind").and_then(Value::as_str) == Some(kind)
}

impl Shared {
    fn now(&self) -> f64 {
        (self.clock)()
    }

    /// Write one row of the stream log. A failure is logged and does not stop the run.
    async fn record_stream_event(&self, event: &Value) {
        let text = |key: &str| text_of(event, key).unwrap_or_default();
        let data = match event.get("data") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            _ => json!({}),
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        let row = json!({
            "attempt": self.attempt,
            "target_id": self.target.id,
            "backend": self.target.backend,
            "kind": text("kind"),
            "entity_id": text("entity_id"),
            "parent_entity_id": text("parent_entity_id"),
            "data": data,
            "ts": ts,
        });
        if let Err(error) = self.database.append_stream(&self.job_id, vec![row]).await {
            tracing::error!(event = "stream.persistence_failed", job_id = self.job_id.as_str(), error = %error, "Stream persistence failed");
        }
    }

    /// Write pending thinking, redacted then capped across the flushes of the block. `end` closes the block.
    async fn flush_thinking(&self, state: &mut State, end: bool) {
        if !state.thinking.is_empty() && !state.block.done {
            let text = redact_text(&state.thinking.concat());
            let room = STREAM_TEXT_CAP.saturating_sub(state.block.stored);
            let chunk: String = text.chars().take(room).collect();
            let capped = state.block.overflow || text.chars().count() > room;
            if !chunk.is_empty() || capped {
                let stored = chunk.chars().count();
                let mut data = Map::new();
                data.insert("text".into(), Value::String(chunk));
                if capped {
                    data.insert("truncated".into(), Value::Bool(true));
                }
                let mut row = Map::new();
                row.insert("kind".into(), json!("assistant.reasoning.delta"));
                row.insert("data".into(), Value::Object(data));
                if let Some(entity) = &state.block.entity {
                    row.insert("entity_id".into(), json!(entity));
                }
                state.block.stored += stored;
                state.block.done = capped;
                self.record_stream_event(&Value::Object(row)).await;
            }
        }
        state.thinking.clear();
        state.block.held = 0;
        state.block.flushed_at = self.now();
        if end {
            state.block = Block {
                flushed_at: state.block.flushed_at,
                ..Block::default()
            };
        }
    }

    fn stop_text_timer(state: &mut State) {
        if let Some(timer) = state.text_block.timer.take() {
            timer.abort();
        }
    }

    /// Write pending assistant text deltas as one row. `end` closes the entity batch.
    async fn flush_text(&self, state: &mut State, end: bool) {
        Self::stop_text_timer(state);
        if state.text_parts.is_empty() && !state.text_block.active {
            return;
        }
        if !state.text_parts.is_empty() {
            let mut row = Map::new();
            row.insert("kind".into(), json!("assistant.text.delta"));
            row.insert("data".into(), json!({"text": state.text_parts.concat()}));
            if let Some(entity) = &state.text_block.entity {
                row.insert("entity_id".into(), json!(entity));
            }
            self.record_stream_event(&Value::Object(row)).await;
        }
        state.text_parts.clear();
        if end {
            state.text_block.entity = None;
            state.text_block.active = false;
            state.text_block.flushed_at = 0.0;
        } else {
            state.text_block.flushed_at = self.now();
        }
    }

    /// Write the pending text when the batch window ends before another event arrives.
    async fn text_deadline(self: Arc<Self>) {
        tokio::time::sleep(self.text_flush).await;
        let mut state = self.state.lock().await;
        // This task is the timer. Drop its handle so that the flush does not abort the task itself.
        drop(state.text_block.timer.take());
        self.flush_text(&mut state, false).await;
    }

    /// Apply one stream event to the telemetry and the stream log.
    async fn consume(self: &Arc<Self>, event: Value, supports_streaming: bool) {
        let mut state = self.state.lock().await;
        let state = &mut *state;
        if kind_is(&event, "assistant.reasoning.delta") {
            self.flush_text(state, true).await;
            let entity = text_of(&event, "entity_id");
            if state.block.entity != entity
                && (!state.thinking.is_empty() || state.block.stored > 0)
            {
                self.flush_thinking(state, true).await;
            }
            if state.block.entity.is_none() && state.thinking.is_empty() && state.block.stored == 0
            {
                state.block.entity = entity;
                state.block.flushed_at = self.now();
            }
            let text = event
                .pointer("/data/text")
                .and_then(Value::as_str)
                .unwrap_or("");
            let room = (2 * STREAM_TEXT_CAP).saturating_sub(state.block.held);
            let kept: String = text.chars().take(room).collect();
            if kept.chars().count() < text.chars().count() {
                state.block.overflow = true;
            }
            state.block.held += kept.chars().count();
            state.thinking.push(kept);
            if state.block.overflow || self.now() - state.block.flushed_at >= THINKING_FLUSH_S {
                self.flush_thinking(state, false).await;
            }
            return;
        }
        if kind_is(&event, "assistant.text.delta") {
            self.flush_thinking(state, true).await;
            let entity = text_of(&event, "entity_id");
            if state.text_block.active && state.text_block.entity != entity {
                self.flush_text(state, true).await;
            }
            if !state.text_block.active {
                state.text_block.entity = entity;
                state.text_block.active = true;
                state.text_block.flushed_at = self.now();
            }
            state.text_parts.push(
                event
                    .pointer("/data/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            );
            if self.now() - state.text_block.flushed_at >= self.text_flush.as_secs_f64() {
                self.flush_text(state, false).await;
            } else if state.text_block.timer.is_none() {
                state.text_block.timer = Some(tokio::spawn(self.clone().text_deadline()));
            }
            return;
        }
        let telemetry = kind_is(&event, "telemetry.updated");
        if !telemetry {
            self.flush_thinking(state, true).await;
            self.flush_text(state, true).await;
        }
        state.consumed_tool_activity =
            state.consumed_tool_activity || kind_is(&event, "tool.started");
        if telemetry {
            let reported = self.apply_telemetry(&event);
            state.streamed_consumption = reported || state.streamed_consumption;
        }
        if supports_streaming {
            self.record_stream_event(&event).await;
        }
    }

    /// Record one telemetry event. Return whether it reported consumption.
    fn apply_telemetry(&self, event: &Value) -> bool {
        let Some(Value::Object(data)) = event.get("data") else {
            return false;
        };
        if let Some(last) = self.attempt_tokens.lock().unwrap().last_mut() {
            *last = counters_from(data);
        }
        CONSUMPTION_KEYS.iter().any(|key| data.contains_key(*key))
    }

    /// Fill the counters that the stream did not report with the counts of the returned result.
    fn merge_returned_tokens(&self, result: &DriverResult) {
        let mut tokens = self.attempt_tokens.lock().unwrap();
        let Some(last) = tokens.last_mut() else {
            return;
        };
        let current = last.as_snapshot();
        let reported = result.tokens;
        let merged = crate::runner::tokens::TokenSnapshot {
            context_used: reported.context_used.or(current.context_used),
            context_window: reported.context_window.or(current.context_window),
            input: reported.input.or(current.input),
            output: reported.output.or(current.output),
            cache_read: reported.cache_read.or(current.cache_read),
            cache_write: reported.cache_write.or(current.cache_write),
        };
        if let Value::Object(map) = merged.to_json() {
            *last = counters_from(&map);
        }
    }
}

/// Runs target invocations against the driver seam and the store.
pub struct Invocation {
    pub database: Arc<Database>,
    pub drivers: Arc<dyn Drivers>,
    clock: Clock,
    text_flush: Duration,
}

impl Invocation {
    pub fn new(database: Arc<Database>, drivers: Arc<dyn Drivers>) -> Self {
        Self {
            database,
            drivers,
            clock: monotonic_clock(),
            text_flush: TEXT_FLUSH,
        }
    }

    /// Use `clock` for the flush windows.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Run one driver invocation. `attempt_tokens` gets a new counter set that the stream events and the returned
    /// result fill. The result is the driver result and whether a tool started.
    pub async fn run_target_invocation(
        &self,
        attempt_tokens: Arc<StdMutex<Vec<TokenCounters>>>,
        params: InvocationParams,
    ) -> (DriverResult, bool) {
        attempt_tokens.lock().unwrap().push(TokenCounters::new());
        let shared = Arc::new(Shared {
            database: self.database.clone(),
            job_id: params.job_id.clone(),
            attempt: params.attempt,
            target: params.target.clone(),
            attempt_tokens,
            clock: self.clock.clone(),
            text_flush: self.text_flush,
            state: Mutex::new(State::default()),
        });
        let supports_streaming = params.supports_streaming;
        let on_event: Option<EventHandler> = supports_streaming.then(|| {
            let shared = shared.clone();
            Arc::new(move |event: Value| -> BoxFuture<'static, ()> {
                let shared = shared.clone();
                Box::pin(async move { shared.consume(event, true).await })
            }) as EventHandler
        });
        let on_spawn: SpawnCallback = {
            let (database, job_id) = (self.database.clone(), params.job_id.clone());
            Box::new(move |pid| {
                Box::pin(async move {
                    if let Err(error) = database.set_pgid(&job_id, i64::from(pid)).await {
                        tracing::warn!(job_id = job_id.as_str(), error = %error, "Worker process group not recorded");
                    }
                })
            })
        };
        let mut request = AttemptRequest::new(params.prompt.clone(), params.cwd.clone());
        request.session_id = params.session_id.clone();
        request.timeout_s = params.timeout_s;
        request.env = params.env.clone();
        request.instructions = params.instructions.clone();
        request.run_dir = params.run_dir.clone();
        request.reasoning = params.reasoning.clone();
        let hooks = ExecuteHooks {
            cancel: params.cancel.clone(),
            on_event,
            on_spawn: Some(on_spawn),
        };
        let span = crate::logging_setup::log_context(&[("target_id", params.target.id.as_str())]);
        let result = self
            .drivers
            .execute(&params.target, request, hooks)
            .instrument(span)
            .await;

        let mut state = shared.state.lock().await;
        let state = &mut *state;
        shared.flush_thinking(state, true).await;
        shared.flush_text(state, true).await;
        let mut result = result;
        if params.cancel.is_cancelled() {
            result = DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled");
        }
        // Returned counts apply only when the stream events did not report consumption.
        if !state.streamed_consumption {
            shared.merge_returned_tokens(&result);
        }
        (result, state.consumed_tool_activity)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use refract_agent_cli::events::{Activity, Event, Evidence, FileChange, ToolStatus};
    use refract_agent_cli::types::Usage;

    use super::*;
    use crate::runner::attempts::harness::{self, ScriptedDrivers, Step, target_with};
    use crate::runner::drivers::{DriverRegistry, event_dict};
    use crate::runner::test_support::capture_logs;
    use crate::runner::tokens::TokenSnapshot;
    use crate::store::testing::{add_job, db_with_project};

    /// A driver that plays a script: each step waits, then sends one event row.
    struct Scripted {
        steps: StdMutex<VecDeque<(u64, Value)>>,
        result: DriverResult,
        pid: Option<u32>,
        seen: StdMutex<Vec<AttemptRequest>>,
        cancel_before_return: bool,
        /// A fake time and the seconds that it advances before each event.
        time: Option<(Arc<StdMutex<f64>>, f64)>,
    }

    impl Scripted {
        fn new(steps: Vec<(u64, Value)>, result: DriverResult) -> Arc<Self> {
            Arc::new(Self {
                steps: StdMutex::new(steps.into()),
                result,
                pid: None,
                seen: StdMutex::default(),
                cancel_before_return: false,
                time: None,
            })
        }
    }

    impl Drivers for Scripted {
        fn available(&self, _target: &TargetConfig) -> bool {
            true
        }

        fn supports_structured_streaming<'a>(
            &'a self,
            _target: &'a TargetConfig,
            _cancel: Option<&'a CancelToken>,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }

        fn execute<'a>(
            &'a self,
            _target: &'a TargetConfig,
            request: AttemptRequest,
            hooks: ExecuteHooks,
        ) -> BoxFuture<'a, DriverResult> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(request);
                if let (Some(pid), Some(on_spawn)) = (self.pid, hooks.on_spawn) {
                    on_spawn(pid).await;
                }
                loop {
                    let step = self.steps.lock().unwrap().pop_front();
                    let Some((delay_ms, row)) = step else { break };
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    if let Some((time, seconds)) = &self.time {
                        *time.lock().unwrap() += seconds;
                    }
                    if let Some(on_event) = &hooks.on_event {
                        on_event(row).await;
                    }
                }
                if self.cancel_before_return {
                    hooks.cancel.cancel();
                }
                self.result.clone()
            })
        }
    }

    fn text(text: &str, entity: Option<&str>) -> Value {
        let mut row = json!({"kind": "assistant.text.delta", "data": {"text": text}});
        if let Some(entity) = entity {
            row["entity_id"] = json!(entity);
        }
        row
    }

    fn thinking(text: &str) -> Value {
        json!({"kind": "assistant.reasoning.delta", "data": {"text": text}})
    }

    fn telemetry(input: i64, output: i64) -> Value {
        json!({"kind": "telemetry.updated", "data": {
            "context_used": null, "context_window": null, "input": input, "output": output,
            "cache_read": null, "cache_write": null}})
    }

    fn success() -> DriverResult {
        DriverResult::new(DriverOutcome::Success, "s1", "done", "", "")
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        db: Arc<Database>,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j1").await;
        Fixture {
            _dir: dir,
            db: Arc::new(db),
        }
    }

    async fn invoke(
        fixture: &Fixture,
        driver: Arc<Scripted>,
        streaming: bool,
    ) -> (DriverResult, bool, Vec<TokenCounters>) {
        invoke_with_flush(fixture, driver, streaming, TEXT_FLUSH).await
    }

    /// `invoke` with another text batch window, for a test that must not depend on how fast the store writes.
    async fn invoke_with_flush(
        fixture: &Fixture,
        driver: Arc<Scripted>,
        streaming: bool,
        text_flush: Duration,
    ) -> (DriverResult, bool, Vec<TokenCounters>) {
        let tokens = Arc::new(StdMutex::new(Vec::new()));
        let mut target = TargetConfig::new("t1", "claude");
        target.model = "m".into();
        let mut params = InvocationParams::new("j1", 2, target, "prompt", ".");
        params.supports_streaming = streaming;
        params.timeout_s = 7;
        params.env.insert("K".into(), "V".into());
        let mut invocation = Invocation::new(fixture.db.clone(), driver);
        invocation.text_flush = text_flush;
        let (result, tool) = invocation
            .run_target_invocation(tokens.clone(), params)
            .await;
        let counters = tokens.lock().unwrap().clone();
        (result, tool, counters)
    }

    fn rows(fixture: &Fixture) -> Vec<Value> {
        let path = fixture.db.stream_path("j1");
        match std::fs::read_to_string(path) {
            Ok(content) => content
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn kinds_and_text(rows: &[Value]) -> Vec<(String, String)> {
        rows.iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap().to_string(),
                    row["data"]["text"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    fn pair(kind: &str, text: &str) -> (String, String) {
        (kind.to_string(), text.to_string())
    }

    #[tokio::test]
    async fn an_event_row_carries_the_attempt_target_and_defaults() {
        let fixture = fixture().await;
        let tool = json!({"kind": "tool.started", "entity_id": "e1", "data": {"tool": "Read"}});
        let driver = Scripted::new(vec![(0, tool)], success());

        let (result, tool_seen, _) = invoke(&fixture, driver.clone(), true).await;

        assert_eq!((result, tool_seen), (success(), true));
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            (
                row["attempt"].clone(),
                row["target_id"].clone(),
                row["backend"].clone(),
                row["kind"].clone()
            ),
            (
                json!(2),
                json!("t1"),
                json!("claude"),
                json!("tool.started")
            )
        );
        assert_eq!(
            (row["entity_id"].clone(), row["parent_entity_id"].clone()),
            (json!("e1"), json!(""))
        );
        assert_eq!(row["data"], json!({"tool": "Read"}));
        assert!(row["ts"].as_u64().unwrap() > 1_000_000_000_000);
        let seen = driver.seen.lock().unwrap();
        assert_eq!(
            (
                seen[0].prompt.as_str(),
                seen[0].timeout_s,
                seen[0].env.get("K").map(String::as_str)
            ),
            ("prompt", 7, Some("V"))
        );
    }

    #[tokio::test]
    async fn without_structured_streaming_no_event_is_stored_or_counted() {
        let fixture = fixture().await;
        let driver = Scripted::new(vec![(0, text("hi", None)), (0, telemetry(1, 2))], success());

        let (_, tool_seen, counters) = invoke(&fixture, driver, false).await;

        assert!(!tool_seen);
        assert!(rows(&fixture).is_empty());
        assert_eq!(counters.len(), 1);
    }

    #[tokio::test]
    async fn returned_tokens_fill_the_counters_when_the_stream_reported_none() {
        let fixture = fixture().await;
        let mut result = success();
        result.tokens = TokenSnapshot {
            input: Some(5),
            output: Some(6),
            ..TokenSnapshot::default()
        };
        let driver = Scripted::new(Vec::new(), result);

        let (_, _, counters) = invoke(&fixture, driver, true).await;

        assert_eq!(counters.len(), 1);
        assert_eq!(
            counters[0].as_snapshot(),
            TokenSnapshot {
                input: Some(5),
                output: Some(6),
                ..TokenSnapshot::default()
            }
        );
    }

    #[tokio::test]
    async fn streamed_consumption_wins_over_the_returned_tokens() {
        let fixture = fixture().await;
        let mut result = success();
        result.tokens = TokenSnapshot {
            input: Some(99),
            output: Some(98),
            ..TokenSnapshot::default()
        };
        let driver = Scripted::new(vec![(0, telemetry(3, 4))], result);

        let (_, _, counters) = invoke(&fixture, driver, true).await;

        assert_eq!(
            counters[0].as_snapshot(),
            TokenSnapshot {
                input: Some(3),
                output: Some(4),
                ..TokenSnapshot::default()
            }
        );
        assert_eq!(rows(&fixture).len(), 1);
    }

    #[tokio::test]
    async fn text_deltas_of_one_entity_are_stored_as_one_row() {
        let fixture = fixture().await;
        let steps = vec![
            (0, text("a", Some("m1"))),
            (0, text("b", Some("m1"))),
            (0, text("c", Some("m1"))),
        ];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        let rows = rows(&fixture);
        assert_eq!(kinds_and_text(&rows), [pair("assistant.text.delta", "abc")]);
        assert_eq!(rows[0]["entity_id"], json!("m1"));
    }

    #[tokio::test]
    async fn a_new_entity_closes_the_text_batch() {
        let fixture = fixture().await;
        let steps = vec![(0, text("a", Some("m1"))), (0, text("b", Some("m2")))];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        assert_eq!(
            kinds_and_text(&rows(&fixture)),
            [
                pair("assistant.text.delta", "a"),
                pair("assistant.text.delta", "b")
            ]
        );
    }

    #[tokio::test]
    async fn the_text_batch_window_ends_after_150_ms_without_another_event() {
        let fixture = fixture().await;
        let steps = vec![(0, text("a", None)), (500, text("b", None))];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        assert_eq!(
            kinds_and_text(&rows(&fixture)),
            [
                pair("assistant.text.delta", "a"),
                pair("assistant.text.delta", "b")
            ]
        );
    }

    #[tokio::test]
    async fn another_event_flushes_pending_text_first() {
        let fixture = fixture().await;
        let steps = vec![
            (0, text("a", None)),
            (0, json!({"kind": "tool.started", "data": {}})),
            (0, text("b", None)),
        ];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        assert_eq!(
            kinds_and_text(&rows(&fixture)),
            [
                pair("assistant.text.delta", "a"),
                pair("tool.started", ""),
                pair("assistant.text.delta", "b")
            ]
        );
    }

    #[tokio::test]
    async fn telemetry_does_not_flush_pending_text() {
        let fixture = fixture().await;
        let steps = vec![
            (0, text("a", None)),
            (0, telemetry(1, 2)),
            (0, text("b", None)),
        ];

        // The window must not end between the two deltas, however slow the telemetry write is.
        let driver = Scripted::new(steps, success());
        invoke_with_flush(&fixture, driver, true, Duration::from_secs(60)).await;

        assert_eq!(
            kinds_and_text(&rows(&fixture)),
            [
                pair("telemetry.updated", ""),
                pair("assistant.text.delta", "ab")
            ]
        );
    }

    #[tokio::test]
    async fn thinking_deltas_are_joined_and_text_closes_the_block() {
        let fixture = fixture().await;
        let steps = vec![(0, thinking("x")), (0, thinking("y")), (0, text("t", None))];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        assert_eq!(
            kinds_and_text(&rows(&fixture)),
            [
                pair("assistant.reasoning.delta", "xy"),
                pair("assistant.text.delta", "t")
            ]
        );
    }

    #[tokio::test]
    async fn thinking_is_redacted_then_capped_at_20000_characters() {
        let fixture = fixture().await;
        let secret = format!("sk-ant-api03-{}", "A".repeat(40));
        let steps = vec![(0, thinking(&format!("{secret} {}", "z".repeat(30_000))))];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1);
        let stored = rows[0]["data"]["text"].as_str().unwrap();
        assert_eq!(stored.chars().count(), 20_000);
        assert!(stored.starts_with("[REDACTED] zzz"), "{}", &stored[..40]);
        assert_eq!(rows[0]["data"]["truncated"], json!(true));
    }

    #[tokio::test]
    async fn a_thinking_block_that_is_over_the_cap_writes_one_row_in_total() {
        let fixture = fixture().await;
        let steps = vec![(0, thinking(&"a".repeat(30_000))), (0, thinking("more"))];

        invoke(&fixture, Scripted::new(steps, success()), true).await;

        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["data"]["truncated"], json!(true));
    }

    #[tokio::test]
    async fn a_cancel_returns_the_cancelled_result_whatever_the_driver_returned() {
        let fixture = fixture().await;
        let driver = Arc::new(Scripted {
            cancel_before_return: true,
            ..Arc::try_unwrap(Scripted::new(Vec::new(), success()))
                .ok()
                .unwrap()
        });

        let (result, _, _) = invoke(&fixture, driver, true).await;

        assert_eq!(
            result,
            DriverResult::new(DriverOutcome::Cancelled, "", "", "cancelled", "cancelled")
        );
    }

    #[tokio::test]
    async fn the_process_id_of_the_worker_is_stored_as_the_process_group() {
        let fixture = fixture().await;
        let driver = Arc::new(Scripted {
            pid: Some(4242),
            ..Arc::try_unwrap(Scripted::new(Vec::new(), success()))
                .ok()
                .unwrap()
        });

        invoke(&fixture, driver, true).await;

        let record = fixture.db.job_record("j1").await.unwrap().unwrap();
        assert_eq!(record["pgid"], json!(4242));
    }

    /// Run one streaming attempt with a fake time. Before each event the time advances by `seconds`, and the
    /// text deadline never ends, so only the events and the fake time decide the rows.
    async fn invoke_timed(
        fixture: &Fixture,
        attempt: i64,
        seconds: f64,
        events: Vec<Value>,
        result: DriverResult,
        cancel: bool,
    ) -> DriverResult {
        let time = Arc::new(StdMutex::new(0.0));
        let driver = Arc::new(Scripted {
            cancel_before_return: cancel,
            time: Some((time.clone(), seconds)),
            ..Arc::try_unwrap(Scripted::new(
                events.into_iter().map(|row| (0, row)).collect(),
                result,
            ))
            .ok()
            .unwrap()
        });
        let mut invocation = Invocation::new(fixture.db.clone(), driver)
            .with_clock(Arc::new(move || *time.lock().unwrap()));
        invocation.text_flush = Duration::from_secs(60);
        let mut params = InvocationParams::new(
            "j1",
            attempt,
            TargetConfig::new("t1", "claude"),
            "prompt",
            ".",
        );
        params.supports_streaming = true;
        let tokens = Arc::new(StdMutex::new(Vec::new()));
        invocation.run_target_invocation(tokens, params).await.0
    }

    fn thinking_of(text: &str, entity: &str) -> Value {
        json!({"kind": "assistant.reasoning.delta", "entity_id": entity, "data": {"text": text}})
    }

    /// The length of the text and the presence of the truncation marker of each row.
    fn sizes(rows: &[Value]) -> Vec<(usize, bool)> {
        rows.iter()
            .map(|row| {
                (
                    row["data"]["text"].as_str().unwrap().chars().count(),
                    row["data"].get("truncated").is_some(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_secret_split_over_two_thinking_deltas_is_redacted_and_the_block_is_capped_once() {
        let fixture = fixture().await;
        let secret = format!("sk-ant-api03-{}", "A".repeat(40));
        let mut events = vec![
            thinking("key sk-ant-"),
            thinking(&format!("api03-{}", "A".repeat(40))),
        ];
        events.extend((0..60).map(|_| thinking(&format!(" {}", "y".repeat(999)))));

        invoke_timed(&fixture, 1, 0.0, events, success(), false).await;

        let rows = rows(&fixture);
        assert_eq!(sizes(&rows), [(20_000, true)]);
        let stored = rows[0]["data"]["text"].as_str().unwrap();
        assert!(!stored.contains(&secret));
        assert!(stored.starts_with("key [REDACTED]"), "{}", &stored[..40]);
    }

    #[tokio::test]
    async fn thinking_is_one_row_that_a_message_end_a_tool_start_or_a_new_entity_closes() {
        let fixture = fixture().await;
        let mut events =
            vec![json!({"kind": "assistant.message.started", "entity_id": "m1", "data": {}})];
        events.extend((0..200).map(|_| thinking_of("ab", "m1")));
        events.extend([
            json!({"kind": "assistant.message.completed", "entity_id": "m1", "data": {}}),
            thinking_of("second ", "m2"),
            thinking_of("block", "m2"),
            json!({"kind": "tool.started", "entity_id": "t1", "data": {"tool": "Bash"}}),
            thinking_of("third", "m3"),
            thinking_of("fourth", "m4"),
        ]);

        invoke_timed(&fixture, 1, 0.0, events, success(), false).await;

        let rows = rows(&fixture);
        let seen: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap(),
                    row["entity_id"].as_str().unwrap(),
                    row["data"]["text"].as_str().unwrap_or(""),
                )
            })
            .collect();
        let first = "ab".repeat(200);
        assert_eq!(
            seen,
            [
                ("assistant.message.started", "m1", ""),
                ("assistant.reasoning.delta", "m1", first.as_str()),
                ("assistant.message.completed", "m1", ""),
                ("assistant.reasoning.delta", "m2", "second block"),
                ("tool.started", "t1", ""),
                ("assistant.reasoning.delta", "m3", "third"),
                ("assistant.reasoning.delta", "m4", "fourth"),
            ]
        );
    }

    #[tokio::test]
    async fn long_thinking_is_written_each_second_and_keeps_all_text() {
        let fixture = fixture().await;
        let events = (0..10).map(|i| thinking(&i.to_string())).collect();

        invoke_timed(&fixture, 1, 0.5, events, success(), false).await;

        let rows = rows(&fixture);
        let texts: Vec<&str> = rows
            .iter()
            .map(|row| row["data"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["012", "34", "56", "78", "9"]);
        assert!(
            rows.iter()
                .all(|row| row["data"].get("truncated").is_none())
        );
    }

    #[tokio::test]
    async fn the_thinking_cap_counts_across_writes_with_one_marker() {
        let fixture = fixture().await;
        let events = (0..10).map(|_| thinking(&"t".repeat(3_000))).collect();

        invoke_timed(&fixture, 1, 2.0, events, success(), false).await;

        let sizes = sizes(&rows(&fixture));
        assert_eq!(sizes.iter().map(|size| size.0).sum::<usize>(), 20_000);
        let marked: Vec<bool> = sizes.iter().map(|size| size.1).collect();
        assert_eq!(marked, [false, false, false, false, false, true]);
    }

    #[tokio::test]
    async fn thinking_at_the_cap_has_no_marker_until_more_arrives() {
        let exact = fixture().await;
        let events = vec![thinking(&"a".repeat(20_000))];

        invoke_timed(&exact, 1, 2.0, events, success(), false).await;

        assert_eq!(sizes(&rows(&exact)), [(20_000, false)]);

        let excess = fixture().await;
        let events = vec![thinking(&"a".repeat(19_999)), thinking("a"), thinking("b")];

        invoke_timed(&excess, 2, 2.0, events, success(), false).await;

        assert_eq!(sizes(&rows(&excess)), [(20_000, false), (0, true)]);
    }

    #[tokio::test]
    async fn thinking_over_twice_the_cap_is_held_bounded_and_marked_truncated() {
        let fixture = fixture().await;
        let events = vec![thinking(&"h".repeat(500_000)), thinking("dropped")];

        invoke_timed(&fixture, 1, 0.0, events, success(), false).await;

        assert_eq!(sizes(&rows(&fixture)), [(20_000, true)]);
    }

    #[tokio::test]
    async fn a_cancel_or_a_failed_result_writes_the_pending_thinking_and_text() {
        type Delta = fn(&str) -> Value;
        let deltas: [(&str, Delta); 2] = [
            ("assistant.reasoning.delta", thinking),
            ("assistant.text.delta", |part| text(part, None)),
        ];
        let failed = DriverResult::new(DriverOutcome::RequestFatal, "", "", "boom", "boom");
        for (kind, delta) in deltas {
            let fixture = fixture().await;
            let events = vec![delta("cancel "), delta("tail")];
            let cancelled = invoke_timed(&fixture, 1, 0.0, events, success(), true).await;
            let events = vec![delta("before "), delta("failure")];
            let result = invoke_timed(&fixture, 2, 0.0, events, failed.clone(), false).await;

            assert_eq!(cancelled.outcome, DriverOutcome::Cancelled);
            assert_eq!(result, failed);
            let rows = rows(&fixture);
            assert_eq!(
                kinds_and_text(&rows),
                [pair(kind, "cancel tail"), pair(kind, "before failure")]
            );
            assert_eq!(
                (rows[0]["attempt"].clone(), rows[1]["attempt"].clone()),
                (json!(1), json!(2))
            );
        }
    }

    #[tokio::test]
    async fn alternating_text_and_thinking_keep_their_order_and_telemetry_splits_neither() {
        let fixture = fixture().await;
        let usage = |input: i64| json!({"kind": "telemetry.updated", "data": {"input": input}});
        let events = vec![
            text("t1a", Some("m1")),
            usage(10),
            text("t1b", Some("m1")),
            thinking_of("r1a", "m1"),
            usage(20),
            thinking_of("r1b", "m1"),
            text("t2", Some("m1")),
            json!({"kind": "tool.started", "entity_id": "tool-1", "data": {"tool": "Read"}}),
            text("t3", Some("m2")),
        ];

        invoke_timed(&fixture, 1, 0.0, events, success(), false).await;

        let rows = rows(&fixture);
        let seen: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["kind"].as_str().unwrap(),
                    row["entity_id"].as_str().unwrap(),
                    row["data"]["text"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("telemetry.updated", "", None),
                ("assistant.text.delta", "m1", Some("t1at1b")),
                ("telemetry.updated", "", None),
                ("assistant.reasoning.delta", "m1", Some("r1ar1b")),
                ("assistant.text.delta", "m1", Some("t2")),
                ("tool.started", "tool-1", None),
                ("assistant.text.delta", "m2", Some("t3")),
            ]
        );
    }

    #[tokio::test]
    async fn a_process_group_that_cannot_be_stored_is_logged_and_the_run_succeeds() {
        let fixture = fixture().await;
        fixture
            .db
            .write(|tx| {
                tx.execute(
                    "CREATE TRIGGER no_pgid BEFORE UPDATE OF pgid ON jobs BEGIN SELECT RAISE(FAIL, 'no job row'); END",
                    [],
                )
            })
            .await
            .unwrap();
        let driver = Arc::new(Scripted {
            pid: Some(1234),
            ..Arc::try_unwrap(Scripted::new(Vec::new(), success()))
                .ok()
                .unwrap()
        });
        let (_guard, events) = capture_logs();

        let (result, _, _) = invoke(&fixture, driver, false).await;

        assert_eq!(result, success());
        assert!(events.lock().unwrap().iter().any(|event| {
            event.level == tracing::Level::WARN
                && event.field("message") == "Worker process group not recorded"
        }));
    }

    /// The events of one library run that the golden transcript records.
    fn library_events(secret: &str) -> Vec<Value> {
        let message = || Some("msg-1".to_owned());
        let tool = |id: &str| Some(id.to_owned());
        let mut events = vec![Event::message_started(message())];
        events.extend((0..12).map(|i| Event::reasoning_delta(format!("step {i}. "), message())));
        events.extend([
            Event::reasoning_delta(format!("the key is {secret} "), message()),
            Event::reasoning_delta("then run it.", message()),
            Event::text_delta("Reading ", message()),
            Event::text_delta("the file.", message()),
            Event::message_completed(message()),
            Event::tool_started(
                "Read",
                Activity::ToolCall,
                json!({"path": "src/app.py"}),
                tool("tool-1"),
            ),
            Event::tool_completed(
                "Read",
                ToolStatus::Completed,
                json!("print('hi')\n"),
                tool("tool-1"),
            ),
            Event::tool_started(
                "Cat",
                Activity::Command,
                json!({"path": "big.log", "password": "hunter2"}),
                tool("tool-2"),
            ),
            Event::tool_completed(
                "Cat",
                ToolStatus::Completed,
                json!("0123456789".repeat(2_500)),
                tool("tool-2"),
            ),
            Event::tool_started(
                "Bash",
                Activity::Command,
                json!({"command": ["echo", {"env": format!("token={secret}")}]}),
                None,
            ),
            Event::tool_completed(
                "Bash",
                ToolStatus::Error,
                json!({"stderr": format!("denied {secret}"), "code": 1}),
                None,
            ),
            Event::file_changed(
                "src/app.py",
                FileChange::Modified,
                Evidence::Reported,
                tool("file-1"),
            ),
            Event::notice("error", "rate limited, retrying", None),
            Event::notice("info", "resumed", None),
            Event::usage_updated(Usage {
                input: Some(120),
                output: Some(45),
                context_used: Some(165),
                context_window: Some(200_000),
                ..Usage::default()
            }),
        ]);
        events.iter().filter_map(event_dict).collect()
    }

    const GOLDEN: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../server/web/src/transcript/fixtures/recorded.jsonl"
    ));

    /// The rows without their time, after a check that each time is an integer.
    fn without_time(mut rows: Vec<Value>) -> Vec<Value> {
        for row in &mut rows {
            let ts = row.as_object_mut().unwrap().remove("ts");
            assert!(ts.is_some_and(|ts| ts.is_u64()), "{row}");
        }
        rows
    }

    fn golden_rows() -> Vec<Value> {
        without_time(
            GOLDEN
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        )
    }

    fn golden_result() -> DriverResult {
        let mut result = success();
        result.cost_usd = Some(0.0123);
        result.num_turns = Some(3);
        result
    }

    /// Every row of the golden transcript except the last one, which the attempt loop writes.
    #[tokio::test]
    async fn the_recorded_events_match_the_golden_transcript() {
        let fixture = fixture().await;
        let secret = format!("sk-ant-api03-{}", "A".repeat(40));
        let time = Arc::new(StdMutex::new(0.0));
        let driver = Scripted::new(
            library_events(&secret)
                .into_iter()
                .map(|row| (0, row))
                .collect(),
            golden_result(),
        );
        // Each reading of the time is a quarter of a second later than the one before it.
        let invocation =
            Invocation::new(fixture.db.clone(), driver).with_clock(Arc::new(move || {
                let mut time = time.lock().unwrap();
                *time += 0.25;
                *time
            }));
        let mut params =
            InvocationParams::new("j1", 1, TargetConfig::new("primary", "codex"), "test", ".");
        params.supports_streaming = true;

        invocation
            .run_target_invocation(Arc::new(StdMutex::new(Vec::new())), params)
            .await;

        let mut golden = golden_rows();
        assert_eq!(golden.pop().unwrap()["kind"], json!("attempt.finished"));
        assert_eq!(without_time(rows(&fixture)), golden);
        assert!(golden.iter().any(|row| row["data"]["truncated"] == true));
        assert!(!GOLDEN.contains(&secret));
    }

    #[tokio::test]
    async fn the_attempt_loop_ends_the_stream_with_the_golden_finished_row() {
        let drivers = ScriptedDrivers::new(vec![Step::new(golden_result())]);
        let job = harness::Fixture::new(drivers, vec![target_with("primary", "codex")]).await;

        let ran = job.go().await;

        assert_eq!(ran.state(), "succeeded");
        let content = std::fs::read_to_string(job.database().stream_path(&ran.job_id)).unwrap();
        let rows = without_time(
            content
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        );
        assert_eq!(rows.last(), golden_rows().last());
    }

    #[tokio::test]
    async fn the_real_driver_registry_fits_the_driver_seam() {
        let fixture = fixture().await;
        let invocation = Invocation::new(fixture.db.clone(), Arc::new(DriverRegistry::new()));
        let dir = tempfile::tempdir().unwrap();
        let params =
            InvocationParams::new("j1", 1, TargetConfig::new("t", "other"), "p", dir.path());
        let tokens = Arc::new(StdMutex::new(Vec::new()));

        let (result, tool_seen) = invocation.run_target_invocation(tokens, params).await;

        assert_eq!(
            (result.outcome, result.error.as_str(), tool_seen),
            (
                DriverOutcome::TargetFatal,
                "Unsupported backend: other",
                false
            )
        );
    }
}
