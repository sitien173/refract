//! Port of `coding_agent_cli/driver.py`: the public extension API for coding-agent CLI drivers.
//!
//! This file holds the driver types and traits. `run` and `check` follow in the same module.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::args::{py_repr, validate_request};
use crate::classify::{RunFacts, StopCause, classify};
use crate::events::{Event, Stream};
use crate::platform::{process_path, resolve_path, which};
use crate::transport::{
    BoxFuture, CancelToken, CleanupHook, LineHandler, ParserFailure, SpawnCallback,
    TransportOptions, TransportOutcome, io_message, run_transport,
};
use crate::types::{Capabilities, Diagnostic, ErrorCode, Request, RunResult, Usage};

/// What a driver needs to start one process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Launch {
    /// The full argv, executable first. No shell reads it.
    pub argv: Vec<String>,
    /// Bytes written to the process stdin. `None` connects stdin to the null device.
    pub stdin: Option<Vec<u8>>,
    /// Files the library reads after the run and before the temporary folder goes away.
    pub read_back: Vec<PathBuf>,
}

/// What a parser learned about one run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    pub final_text: Option<String>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
    pub num_turns: Option<i64>,
    pub stop_reason: Option<String>,
    pub error: Option<Diagnostic>,
    pub error_text: String,
}

/// A request that a driver rejects. Python raises `RequestError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestError {
    pub code: ErrorCode,
    pub message: String,
}

impl RequestError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        RequestError {
            code,
            message: message.into(),
        }
    }
}

impl From<Diagnostic> for RequestError {
    fn from(diagnostic: Diagnostic) -> Self {
        RequestError {
            code: diagnostic.code,
            message: diagnostic.message,
        }
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RequestError {}

/// Bytes that the library read from files after the process exit, in insertion order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadBack {
    entries: Vec<(PathBuf, Vec<u8>)>,
}

impl ReadBack {
    /// Add a file. A second insert for the same path replaces the bytes and keeps the position.
    pub fn insert(&mut self, path: PathBuf, data: Vec<u8>) {
        match self
            .entries
            .iter_mut()
            .find(|(existing, _)| *existing == path)
        {
            Some(entry) => entry.1 = data,
            None => self.entries.push((path, data)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Path, &[u8])> {
        self.entries
            .iter()
            .map(|(path, data)| (path.as_path(), data.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl FromIterator<(PathBuf, Vec<u8>)> for ReadBack {
    fn from_iter<I: IntoIterator<Item = (PathBuf, Vec<u8>)>>(iter: I) -> Self {
        let mut read_back = ReadBack::default();
        for (path, data) in iter {
            read_back.insert(path, data);
        }
        read_back
    }
}

/// The result of a parser step. The error text plays the role of the Python exception.
pub type ParseResult<T> = Result<T, String>;

/// Turns the lines of one run into events and facts.
pub trait Parser: Send {
    fn feed_json(&mut self, obj: &Map<String, Value>) -> ParseResult<Vec<Event>>;

    fn feed_text(&mut self, line: &str, stream: Stream) -> ParseResult<Vec<Event>>;

    fn finish(&mut self, read_back: &ReadBack) -> ParseResult<Facts>;
}

/// One backend CLI.
pub trait CliDriver: Send + Sync {
    fn name(&self) -> &'static str;

    /// The default executable name that the driver looks up on `PATH`.
    fn executable(&self) -> &'static str;

    /// The longest line, in bytes, that the transport keeps.
    fn max_line_bytes(&self) -> usize {
        16 * 1024 * 1024
    }

    fn launch(&self, req: &Request, exe: &Path, tmp: &Path) -> Result<Launch, RequestError>;

    fn parser(&self, req: &Request) -> ParseResult<Box<dyn Parser>>;

    /// Return bytes that the driver reads after the process exits and before `Parser::finish`.
    fn post_exit_read_back(
        &self,
        _req: &Request,
        _session_id: Option<&str>,
    ) -> ParseResult<HashMap<PathBuf, Vec<u8>>> {
        Ok(HashMap::new())
    }
}

/// The sink for events. The future that it returns completes when the consumer has taken the event.
pub type EventSink = Box<dyn FnMut(Event) -> BoxFuture<'static, ()> + Send>;

/// Wrap a plain function as an `EventSink`.
pub fn event_sink(mut handler: impl FnMut(Event) + Send + 'static) -> EventSink {
    Box::new(move |event| {
        handler(event);
        Box::pin(std::future::ready(()))
    })
}

/// The caller hooks of one run. Python passes them as keyword arguments of `CliDriver.run`.
#[derive(Default)]
pub struct RunOptions {
    pub on_event: Option<EventSink>,
    pub cancel: Option<CancelToken>,
    pub on_spawn: Option<SpawnCallback>,
}

/// Remove the temporary folder. Return false when a removal failed.
fn remove_tmp(tmp: &Path) -> bool {
    if !tmp.exists() {
        return true;
    }
    std::fs::remove_dir_all(tmp).is_ok()
}

/// Create a private temporary folder, like Python `tempfile.mkdtemp(prefix="coding-agent-cli-")`.
fn make_tmp() -> std::io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    let mut last = None;
    for _ in 0..100 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            "coding-agent-cli-{:x}{:x}{:x}",
            std::process::id(),
            nanos,
            count
        ));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free temporary folder name")))
}

/// The per-run state that the transport dispatcher updates for each line.
struct RunState<'a> {
    req: &'a Request,
    parser: Box<dyn Parser>,
    on_event: Option<EventSink>,
    sequence: u64,
    current: String,
    open_messages: Vec<Option<String>>,
    parser_error: Option<String>,
    seen_session_id: Option<String>,
    last_usage: Option<Usage>,
}

impl RunState<'_> {
    async fn emit(&mut self, event: Event) {
        self.sequence += 1;
        match &event {
            Event::SessionIdentified { session_id, .. } => {
                self.seen_session_id = Some(session_id.clone())
            }
            Event::UsageUpdated { usage, .. } => self.last_usage = Some(usage.clone()),
            _ => {}
        }
        if let Some(sink) = self.on_event.as_mut() {
            sink(event.with_sequence(self.sequence)).await;
        }
    }

    async fn handle_line(&mut self, stream: Stream, line: String) -> Result<(), ParserFailure> {
        let mut object = None;
        if stream == Stream::Stdout
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&line)
        {
            object = Some(map);
        }
        if self.req.raw_events
            && let Some(map) = &object
        {
            self.emit(Event::raw(Stream::Stdout, map.clone())).await;
        }
        let produced = match &object {
            Some(map) => self.parser.feed_json(map),
            None => self.parser.feed_text(&line, stream),
        };
        let events = match produced {
            Ok(events) => events,
            Err(message) => {
                self.parser_error = Some(message.clone());
                return Err(ParserFailure(message));
            }
        };
        for event in events {
            match &event {
                Event::RunCompleted { .. } => {
                    let message = "parser must not emit RunCompleted".to_string();
                    self.parser_error = Some(message.clone());
                    return Err(ParserFailure(message));
                }
                Event::MessageStarted { entity_id, .. } => {
                    self.current.clear();
                    self.open_messages.push(entity_id.clone());
                }
                Event::MessageCompleted { entity_id, .. } => {
                    if let Some(position) =
                        self.open_messages.iter().position(|open| open == entity_id)
                    {
                        self.open_messages.remove(position);
                    }
                }
                Event::TextDelta { text, .. } => self.current.push_str(text),
                _ => {}
            }
            self.emit(event).await;
        }
        Ok(())
    }
}

impl LineHandler for RunState<'_> {
    fn on_line(
        &mut self,
        stream: Stream,
        line: String,
    ) -> BoxFuture<'_, Result<(), ParserFailure>> {
        Box::pin(self.handle_line(stream, line))
    }
}

async fn complete(result: RunResult, on_event: &mut Option<EventSink>, sequence: u64) -> RunResult {
    if let Some(sink) = on_event.as_mut() {
        sink(Event::run_completed(result.clone(), sequence + 1)).await;
    }
    result
}

fn request_stop(run: RunFacts) -> RunResult {
    classify(&run, &Facts::default(), "")
}

/// Run one request with a supervised process and temporary-file cleanup.
pub async fn run(driver: &dyn CliDriver, req: &Request, options: RunOptions) -> RunResult {
    let RunOptions {
        mut on_event,
        cancel,
        on_spawn,
    } = options;

    if let Some(error) = validate_request(req) {
        let result = request_stop(RunFacts {
            request_error: Some(error),
            ..RunFacts::default()
        });
        return complete(result, &mut on_event, 0).await;
    }
    if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
        let result = request_stop(RunFacts {
            stop_cause: StopCause::Cancelled,
            ..RunFacts::default()
        });
        return complete(result, &mut on_event, 0).await;
    }
    let exe_name = req
        .executable
        .as_deref()
        .unwrap_or_else(|| driver.executable());
    let search_path = req.env.get("PATH").cloned().unwrap_or_else(process_path);
    let Some(executable) = which(exe_name, &search_path) else {
        let spawn = Diagnostic::new(
            ErrorCode::MissingCli,
            format!("executable {} was not found", py_repr(exe_name)),
        );
        let result = request_stop(RunFacts {
            spawn_error: Some(spawn),
            ..RunFacts::default()
        });
        return complete(result, &mut on_event, 0).await;
    };
    let tmp = match make_tmp() {
        Ok(tmp) => tmp,
        Err(error) => {
            // Python lets the `OSError` of `mkdtemp` escape. This port classifies it as a spawn failure.
            let spawn = Diagnostic::new(
                ErrorCode::SpawnFailed,
                format!(
                    "could not create a temporary folder: {}",
                    io_message(&error)
                ),
            );
            let result = request_stop(RunFacts {
                spawn_error: Some(spawn),
                ..RunFacts::default()
            });
            return complete(result, &mut on_event, 0).await;
        }
    };

    let mut outcome = TransportOutcome::default();
    let mut facts = Facts::default();
    let mut request_error: Option<Diagnostic> = None;
    let mut cleanup_failed = false;
    let mut read_back = ReadBack::default();
    let mut state: Option<RunState<'_>> = None;
    let mut parser_error: Option<String> = None;

    match driver.launch(req, &executable, &tmp) {
        Err(error) => request_error = Some(Diagnostic::new(error.code, error.message)),
        Ok(launch) => match driver.parser(req) {
            Err(message) => parser_error = Some(message),
            Ok(parser) => {
                let mut run_state = RunState {
                    req,
                    parser,
                    on_event: on_event.take(),
                    sequence: 0,
                    current: String::new(),
                    open_messages: Vec::new(),
                    parser_error: None,
                    seen_session_id: None,
                    last_usage: None,
                };
                let launch_read_back = launch.read_back.clone();
                let hook_tmp = tmp.clone();
                let hook_failed = &mut cleanup_failed;
                let hook_read_back = &mut read_back;
                let hook: CleanupHook<'_> = Box::new(move || {
                    for path in &launch_read_back {
                        if let Ok(data) = std::fs::read(path) {
                            hook_read_back.insert(path.clone(), data);
                        }
                    }
                    if !remove_tmp(&hook_tmp) {
                        *hook_failed = true;
                    }
                });
                let options = TransportOptions {
                    stdin: launch.stdin.clone(),
                    env: Some(req.env.clone()),
                    cwd: Some(req.cwd.clone()),
                    max_line_bytes: driver.max_line_bytes(),
                    timeout_s: req.timeout_s,
                    idle_timeout_s: req.idle_timeout_s,
                    cancel: cancel.clone(),
                    on_spawn,
                    cleanup_timeout_s: 3.0,
                    ..TransportOptions::default()
                };
                outcome = run_transport(&launch.argv, &mut run_state, options, Some(hook)).await;

                let mut hook_error: Option<String> = None;
                if outcome.spawn_failure.is_none() {
                    let session = run_state
                        .seen_session_id
                        .clone()
                        .filter(|id| !id.is_empty())
                        .or_else(|| req.session_id.clone());
                    match driver.post_exit_read_back(req, session.as_deref()) {
                        Ok(extra) => {
                            for (path, data) in extra {
                                read_back.insert(path, data);
                            }
                        }
                        Err(message) => {
                            run_state.parser_error = Some(match run_state.parser_error.take() {
                                None => message.clone(),
                                Some(previous) => {
                                    format!("{previous}; post-exit read-back: {message}")
                                }
                            });
                            hook_error = Some(message);
                        }
                    }
                }
                match run_state.parser.finish(&read_back) {
                    Ok(finished) => facts = finished,
                    Err(message) => {
                        let mut text = message;
                        if let Some(hook_error) = &hook_error {
                            text.push_str(&format!("; post-exit read-back: {hook_error}"));
                        }
                        run_state.parser_error = Some(text);
                    }
                }
                for entity_id in std::mem::take(&mut run_state.open_messages) {
                    run_state.emit(Event::message_completed(entity_id)).await;
                }
                if facts.usage != Usage::default()
                    && Some(&facts.usage) != run_state.last_usage.as_ref()
                {
                    run_state
                        .emit(Event::usage_updated(facts.usage.clone()))
                        .await;
                }
                parser_error = run_state.parser_error.take();
                on_event = run_state.on_event.take();
                state = Some(run_state);
            }
        },
    }
    if !remove_tmp(&tmp) {
        cleanup_failed = true;
    }

    let (text, sequence) = match &state {
        Some(run_state) => (run_state.current.clone(), run_state.sequence),
        None => (String::new(), 0),
    };
    let run_facts = RunFacts {
        stop_cause: outcome.stop_cause,
        returncode: outcome.returncode,
        stderr_tail: outcome.stderr_tail.clone(),
        request_error,
        spawn_error: outcome
            .spawn_failure
            .map(|code| Diagnostic::new(code, outcome.spawn_failure_message.clone())),
        stdin_failed: outcome
            .stdin_failure
            .then(|| outcome.stdin_failure_message.clone()),
        parser_error: parser_error
            .filter(|message| !message.is_empty())
            .or_else(|| {
                Some(outcome.parser_failure_message.clone()).filter(|message| !message.is_empty())
            }),
        cleanup_incomplete: cleanup_failed || outcome.cleanup_incomplete,
        line_too_long: outcome.line_too_long,
        duration_s: outcome.duration_s,
    };
    let result = classify(&run_facts, &facts, &text);
    complete(result, &mut on_event, sequence).await
}

static CHECK_CACHE: LazyLock<Mutex<HashMap<(PathBuf, u128), Capabilities>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Collects the lines of a probe run.
#[derive(Default)]
struct Collect {
    output: Vec<String>,
    errors: Vec<String>,
}

impl LineHandler for Collect {
    fn on_line(
        &mut self,
        stream: Stream,
        line: String,
    ) -> BoxFuture<'_, Result<(), ParserFailure>> {
        match stream {
            Stream::Stdout => self.output.push(line),
            Stream::Stderr => self.errors.push(line),
        }
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Probe an executable with `--version` and `--help`. A success is cached by path and modification time.
pub async fn check(
    driver: &dyn CliDriver,
    executable: Option<&str>,
    env: Option<&BTreeMap<String, String>>,
    refresh: bool,
) -> Capabilities {
    let name = executable.unwrap_or_else(|| driver.executable());
    let search_path = env
        .and_then(|env| env.get("PATH").cloned())
        .unwrap_or_else(process_path);
    let Some(resolved) = which(name, &search_path) else {
        return Capabilities::unavailable();
    };
    let Ok(path) = resolve_path(&resolved) else {
        return Capabilities::unavailable();
    };
    let Some(mtime) = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_nanos())
    else {
        return Capabilities::unavailable();
    };
    let key = (path.clone(), mtime);
    if !refresh
        && let Some(cached) = CHECK_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
    {
        return cached.clone();
    }
    let mut version = String::new();
    let mut success = true;
    for arg in ["--version", "--help"] {
        let mut collect = Collect::default();
        let argv = vec![path.to_string_lossy().into_owned(), arg.to_string()];
        let options = TransportOptions {
            env: env.cloned(),
            timeout_s: Some(5.0),
            ..TransportOptions::default()
        };
        // Python raises `TimeoutError` when the probe exceeds 16 s. This port reports the driver as unavailable.
        let probe = tokio::time::timeout(
            Duration::from_secs(16),
            run_transport(&argv, &mut collect, options, None),
        )
        .await;
        let Ok(outcome) = probe else {
            success = false;
            break;
        };
        if outcome.stop_cause != StopCause::Exited
            || outcome.returncode != Some(0)
            || outcome.spawn_failure.is_some()
        {
            success = false;
            break;
        }
        if arg == "--version" {
            version = collect
                .output
                .first()
                .or_else(|| collect.errors.first())
                .cloned()
                .unwrap_or_default();
        }
    }
    let capabilities = Capabilities {
        available: success,
        executable: Some(path),
        version: Some(version).filter(|version| !version.is_empty()),
        structured_streaming: success.then_some(true),
    };
    if success {
        CHECK_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, capabilities.clone());
    }
    capabilities
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::transport::test_support::TempDir;
    use crate::types::Outcome;

    struct Silent;

    impl Parser for Silent {
        fn feed_json(&mut self, _obj: &Map<String, Value>) -> ParseResult<Vec<Event>> {
            Ok(Vec::new())
        }

        fn feed_text(&mut self, _line: &str, _stream: Stream) -> ParseResult<Vec<Event>> {
            Ok(Vec::new())
        }

        fn finish(&mut self, _read_back: &ReadBack) -> ParseResult<Facts> {
            Ok(Facts::default())
        }
    }

    struct Stub {
        reject: Option<RequestError>,
        parser_error: Option<&'static str>,
        seen_tmp: Mutex<Option<PathBuf>>,
    }

    impl Stub {
        fn ok() -> Self {
            Stub {
                reject: None,
                parser_error: None,
                seen_tmp: Mutex::new(None),
            }
        }

        fn rejecting(code: ErrorCode, message: &str) -> Self {
            Stub {
                reject: Some(RequestError::new(code, message)),
                ..Stub::ok()
            }
        }
    }

    impl CliDriver for Stub {
        fn name(&self) -> &'static str {
            "stub"
        }

        fn executable(&self) -> &'static str {
            "stub-cli"
        }

        fn launch(&self, _req: &Request, exe: &Path, tmp: &Path) -> Result<Launch, RequestError> {
            *self.seen_tmp.lock().unwrap() = Some(tmp.to_path_buf());
            match &self.reject {
                Some(error) => Err(error.clone()),
                None => Ok(Launch {
                    argv: vec![exe.to_string_lossy().into_owned()],
                    ..Launch::default()
                }),
            }
        }

        fn parser(&self, _req: &Request) -> ParseResult<Box<dyn Parser>> {
            match self.parser_error {
                Some(message) => Err(message.to_string()),
                None => Ok(Box::new(Silent)),
            }
        }
    }

    fn collect() -> (EventSink, Arc<Mutex<Vec<Event>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        (
            event_sink(move |event| sink.lock().unwrap().push(event)),
            seen,
        )
    }

    async fn run_stub(
        stub: &Stub,
        req: &Request,
        cancel: Option<CancelToken>,
    ) -> (RunResult, Vec<Event>) {
        let (sink, seen) = collect();
        let result = run(
            stub,
            req,
            RunOptions {
                on_event: Some(sink),
                cancel,
                on_spawn: None,
            },
        )
        .await;
        let events = seen.lock().unwrap().clone();
        (result, events)
    }

    fn only_completion(events: &[Event], result: &RunResult) {
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind(), "run.completed");
        assert_eq!(events[0].sequence(), 1);
        let Event::RunCompleted {
            result: completed, ..
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(&**completed, result);
    }

    #[tokio::test]
    async fn a_missing_cwd_is_a_request_fatal_bad_cwd_with_one_completion_event() {
        let dir = TempDir::new();
        let req = Request::new("stub", "p", dir.path().join("missing"));
        let (result, events) = run_stub(&Stub::ok(), &req, None).await;
        assert_eq!(result.outcome, Outcome::RequestFatal);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::BadCwd,
                "cwd is not an existing directory"
            ))
        );
        only_completion(&events, &result);
    }

    #[tokio::test]
    async fn a_cancel_that_is_set_before_the_start_gives_cancelled_without_a_launch() {
        let dir = TempDir::new();
        let req = Request::new("stub", "p", dir.path());
        let cancel = CancelToken::new();
        cancel.cancel();
        let stub = Stub::rejecting(ErrorCode::InvalidArgs, "must not run");
        let (result, events) = run_stub(&stub, &req, Some(cancel)).await;
        assert_eq!(result.outcome, Outcome::Cancelled);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(ErrorCode::Cancelled, "run cancelled"))
        );
        only_completion(&events, &result);
    }

    #[tokio::test]
    async fn an_executable_that_is_not_on_path_is_missing_cli() {
        let dir = TempDir::new();
        let mut req = Request::new("stub", "p", dir.path());
        req.executable = Some("refract-no-such-cli".into());
        req.env
            .insert("PATH".into(), dir.path().to_string_lossy().into_owned());
        let (result, events) = run_stub(&Stub::ok(), &req, None).await;
        assert_eq!(result.outcome, Outcome::AgentFatal);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::MissingCli,
                "executable 'refract-no-such-cli' was not found"
            ))
        );
        only_completion(&events, &result);
    }

    #[tokio::test]
    async fn a_launch_rejection_is_request_fatal_with_the_driver_code_and_removes_the_temp_folder()
    {
        let dir = TempDir::new();
        let python = crate::transport::test_support::python();
        let mut req = Request::new("stub", "p", dir.path());
        req.executable = Some(python.to_string());
        let stub = Stub::rejecting(ErrorCode::UnsupportedOption, "no");
        let (result, events) = run_stub(&stub, &req, None).await;
        assert_eq!(result.outcome, Outcome::RequestFatal);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(ErrorCode::UnsupportedOption, "no"))
        );
        only_completion(&events, &result);
        let tmp = stub.seen_tmp.lock().unwrap().clone().expect("launch ran");
        assert!(!tmp.exists(), "the temporary folder must be gone");
    }

    #[tokio::test]
    async fn a_parser_that_cannot_be_built_is_a_parser_error() {
        let dir = TempDir::new();
        let python = crate::transport::test_support::python();
        let mut req = Request::new("stub", "p", dir.path());
        req.executable = Some(python.to_string());
        let stub = Stub {
            parser_error: Some("ValueError: bad session"),
            ..Stub::ok()
        };
        let (result, events) = run_stub(&stub, &req, None).await;
        assert_eq!(result.outcome, Outcome::AgentFatal);
        assert_eq!(
            result.error,
            Some(Diagnostic::new(
                ErrorCode::ParserError,
                "ValueError: bad session"
            ))
        );
        only_completion(&events, &result);
    }

    #[tokio::test]
    async fn check_reports_a_missing_executable_as_unavailable() {
        let dir = TempDir::new();
        let env = BTreeMap::from([(
            "PATH".to_string(),
            dir.path().to_string_lossy().into_owned(),
        )]);
        let capabilities = check(&Stub::ok(), None, Some(&env), true).await;
        assert_eq!(capabilities, Capabilities::unavailable());
    }
}
