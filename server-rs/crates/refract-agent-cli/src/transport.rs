//! A two-pipe subprocess transport with supervised
//! process-tree cleanup.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::classify::StopCause;
use crate::events::Stream;
use crate::platform::{
    TERM_GRACE, configure_process_group, force_kill_process_tree, hold_process, kill_process_tree,
    kill_process_tree_on_drop, kill_tree_by_parent, prepare_command, track_process_tree,
};
use crate::types::ErrorCode;

/// How many bytes of stderr the outcome keeps.
pub const TAIL_BYTES: usize = 64 * 1024;
/// The size of one pipe read.
pub const READ_BYTES: usize = 64 * 1024;
/// The default longest line that the transport keeps.
pub const DEFAULT_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// A boxed future, as the line handler and the callbacks return it.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A parser-side failure. The transport turns it into a stop of the run and keeps the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParserFailure(pub String);

/// A cancel signal that any number of clones share. It plays the role of `asyncio.Event`.
#[derive(Debug, Clone)]
pub struct CancelToken {
    sender: Arc<watch::Sender<bool>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        CancelToken::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        CancelToken {
            sender: Arc::new(watch::channel(false).0),
        }
    }

    /// Set the signal. It stays set.
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }

    /// Wait until the signal is set.
    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        let _ = receiver.wait_for(|value| *value).await;
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.sender.subscribe()
    }
}

/// What the transport saw. `stop_cause` is the first cause that ended the run.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportOutcome {
    pub stop_cause: StopCause,
    pub returncode: Option<i64>,
    pub stderr_tail: String,
    pub spawn_failure: Option<ErrorCode>,
    pub spawn_failure_message: String,
    pub stdin_failure: bool,
    pub stdin_failure_message: String,
    pub parser_failure_message: String,
    pub line_too_long: bool,
    pub cleanup_incomplete: bool,
    pub duration_s: f64,
}

impl Default for TransportOutcome {
    fn default() -> Self {
        TransportOutcome {
            stop_cause: StopCause::Exited,
            returncode: None,
            stderr_tail: String::new(),
            spawn_failure: None,
            spawn_failure_message: String::new(),
            stdin_failure: false,
            stdin_failure_message: String::new(),
            parser_failure_message: String::new(),
            line_too_long: false,
            cleanup_incomplete: false,
            duration_s: 0.0,
        }
    }
}

/// Receives each decoded line, one at a time and in order.
pub trait LineHandler: Send {
    fn on_line(&mut self, stream: Stream, line: String)
    -> BoxFuture<'_, Result<(), ParserFailure>>;
}

impl<F> LineHandler for F
where
    F: FnMut(Stream, String) -> BoxFuture<'static, Result<(), ParserFailure>> + Send,
{
    fn on_line(
        &mut self,
        stream: Stream,
        line: String,
    ) -> BoxFuture<'_, Result<(), ParserFailure>> {
        self(stream, line)
    }
}

/// Called with the process ID right after the spawn. The returned future runs next to the transport
/// and is dropped at cleanup if it is still pending.
pub type SpawnCallback = Box<dyn FnOnce(u32) -> BoxFuture<'static, ()> + Send>;

/// Runs once, after the process cleanup and inside the cleanup deadline.
pub type CleanupHook<'a> = Box<dyn FnOnce() + Send + 'a>;

/// The knobs of `run_transport`.
pub struct TransportOptions {
    pub stdin: Option<Vec<u8>>,
    /// Overlay on the inherited environment.
    pub env: Option<BTreeMap<String, String>>,
    pub cwd: Option<PathBuf>,
    pub max_line_bytes: usize,
    pub timeout_s: Option<f64>,
    pub idle_timeout_s: Option<f64>,
    pub cancel: Option<CancelToken>,
    pub on_spawn: Option<SpawnCallback>,
    pub cleanup_timeout_s: f64,
    pub eof_timeout_s: f64,
}

impl Default for TransportOptions {
    fn default() -> Self {
        TransportOptions {
            stdin: None,
            env: None,
            cwd: None,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            timeout_s: None,
            idle_timeout_s: None,
            cancel: None,
            on_spawn: None,
            cleanup_timeout_s: 10.0,
            eof_timeout_s: 0.2,
        }
    }
}

/// The cause that the loop latched. A parser failure reports as `Exited` to the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Exited,
    Cancelled,
    Timeout,
    IdleTimeout,
    ParserFailure,
}

impl Stop {
    fn cause(self) -> StopCause {
        match self {
            Stop::Exited | Stop::ParserFailure => StopCause::Exited,
            Stop::Cancelled => StopCause::Cancelled,
            Stop::Timeout => StopCause::Timeout,
            Stop::IdleTimeout => StopCause::IdleTimeout,
        }
    }
}

#[derive(Default)]
struct State {
    idle: Option<Duration>,
    idle_deadline: Option<Instant>,
    paused_idle: Duration,
    callback_busy: bool,
    callback_failed: bool,
    line_too_long: bool,
    parser_failure_message: String,
    stderr_tail: Vec<u8>,
    /// Lines in the queue that the dispatcher has not taken yet.
    queued: usize,
}

struct Shared {
    state: Mutex<State>,
    activity: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

type Line = (Stream, Vec<u8>);

/// Seconds as a duration. A value too large for a duration becomes a very long one.
pub(crate) fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::from_secs(u64::from(u32::MAX)))
}

/// An I/O error as Python shows it in `OSError.strerror`: the system text without the code suffix.
pub(crate) fn io_message(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(index) if text.ends_with(')') => text[..index].to_string(),
        _ => text,
    }
}

fn exception_name(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::BrokenPipe => "BrokenPipeError",
        io::ErrorKind::ConnectionReset => "ConnectionResetError",
        _ => "OSError",
    }
}

fn return_code(status: &ExitStatus) -> Option<i64> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .map(i64::from)
            .or_else(|| status.signal().map(|signal| -i64::from(signal)))
    }
    #[cfg(not(unix))]
    {
        // Windows reports an unsigned exit code, for example 3221225786 for a Ctrl+C exit.
        status.code().map(|code| i64::from(code as u32))
    }
}

fn spawn_child(
    argv: &[String],
    piped_stdin: bool,
    env: Option<&BTreeMap<String, String>>,
    cwd: Option<&Path>,
) -> Result<Child, (ErrorCode, String)> {
    let command =
        prepare_command(argv).map_err(|error| (ErrorCode::SpawnFailed, io_message(&error)))?;
    let Some((program, args)) = command.split_first() else {
        return Err((ErrorCode::SpawnFailed, "empty command".to_string()));
    };
    let mut process = Command::new(program);
    process.args(args);
    process.stdin(if piped_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    process.stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    if let Some(env) = env {
        process.envs(env);
    }
    // The kill on drop is a last resort when the caller drops the run. The cleanup kills the whole tree.
    process.kill_on_drop(true);
    configure_process_group(&mut process);
    process.spawn().map_err(|error| {
        let code = if error.kind() == io::ErrorKind::NotFound {
            ErrorCode::MissingCli
        } else {
            ErrorCode::SpawnFailed
        };
        (code, io_message(&error))
    })
}

async fn write_stdin(mut stdin: ChildStdin, payload: Vec<u8>) -> io::Result<()> {
    stdin.write_all(&payload).await?;
    stdin.flush().await
    // Dropping the pipe closes it and signals the end of the input.
}

/// Kills the tree of a run that is dropped before its cleanup finished, for example by a timeout around it.
struct DropGuard {
    pid: u32,
    armed: bool,
}

impl Drop for DropGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_process_tree_on_drop(self.pid);
        }
    }
}

async fn wait_child(
    mut child: Child,
    exit: oneshot::Sender<io::Result<ExitStatus>>,
    kill: oneshot::Receiver<()>,
) {
    let status = tokio::select! {
        status = child.wait() => status,
        // A kill request, or a dropped sender, kills the leader. This backs up the tree kill.
        _ = kill => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    let _ = exit.send(status);
}

async fn read_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    stream: Stream,
    queue: mpsc::Sender<Line>,
    shared: Arc<Shared>,
    max_line_bytes: usize,
) {
    let mut buffer = vec![0u8; READ_BYTES];
    let mut pending: Vec<u8> = Vec::new();
    let mut discarding = false;
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let chunk = &buffer[..read];
        {
            let now = Instant::now();
            let mut state = shared.state();
            if stream == Stream::Stderr {
                state.stderr_tail.extend_from_slice(chunk);
                if state.stderr_tail.len() > TAIL_BYTES {
                    let excess = state.stderr_tail.len() - TAIL_BYTES;
                    state.stderr_tail.drain(..excess);
                }
            }
            if let Some(idle) = state.idle {
                if state.callback_busy {
                    state.paused_idle = idle;
                } else {
                    state.idle_deadline = Some(now + idle);
                }
            }
        }
        shared.activity.notify_one();
        let mut offset = 0;
        while offset < chunk.len() {
            let newline = chunk[offset..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|index| offset + index);
            let end = newline.unwrap_or(chunk.len());
            let part = &chunk[offset..end];
            let next = end + usize::from(newline.is_some());
            if discarding {
                if newline.is_some() {
                    discarding = false;
                }
                offset = next;
                continue;
            }
            if pending.len() + part.len() > max_line_bytes {
                shared.state().line_too_long = true;
                pending.clear();
                discarding = newline.is_none();
                offset = next;
                continue;
            }
            pending.extend_from_slice(part);
            if newline.is_some() {
                if pending.last() == Some(&b'\r') {
                    pending.pop();
                }
                if !enqueue(&queue, &shared, stream, std::mem::take(&mut pending)).await {
                    return;
                }
            }
            offset = next;
        }
    }
    if !pending.is_empty() && !discarding {
        enqueue(&queue, &shared, stream, pending).await;
    }
}

/// Put one line in the queue. Return false when the dispatcher is gone.
async fn enqueue(
    queue: &mpsc::Sender<Line>,
    shared: &Shared,
    stream: Stream,
    line: Vec<u8>,
) -> bool {
    shared.state().queued += 1;
    if queue.send((stream, line)).await.is_err() {
        let mut state = shared.state();
        state.queued = state.queued.saturating_sub(1);
        return false;
    }
    true
}

/// Hand each queued line to the handler, one at a time. It ends when both readers are done.
async fn dispatch(
    queue: &mut mpsc::Receiver<Line>,
    handler: &mut dyn LineHandler,
    shared: &Shared,
) {
    while let Some((stream, raw)) = queue.recv().await {
        {
            let mut state = shared.state();
            state.queued = state.queued.saturating_sub(1);
            if state.callback_failed {
                continue;
            }
            state.callback_busy = true;
            if let (Some(idle), Some(deadline)) = (state.idle, state.idle_deadline) {
                state.paused_idle = if state.queued > 0 {
                    idle
                } else {
                    deadline.saturating_duration_since(Instant::now())
                };
            }
        }
        shared.activity.notify_one();
        let line = String::from_utf8_lossy(&raw).into_owned();
        let result = handler.on_line(stream, line).await;
        {
            let mut state = shared.state();
            if let Err(failure) = result {
                state.parser_failure_message = failure.0;
                state.callback_failed = true;
            }
            state.callback_busy = false;
            if let Some(idle) = state.idle {
                if state.queued > 0 {
                    state.paused_idle = idle;
                }
                state.idle_deadline = Some(Instant::now() + state.paused_idle);
            }
        }
        shared.activity.notify_one();
    }
}

async fn wait_for_cancel(receiver: &mut Option<watch::Receiver<bool>>) {
    match receiver {
        Some(receiver) => {
            let _ = receiver.wait_for(|value| *value).await;
        }
        None => std::future::pending::<()>().await,
    }
}

async fn join_writer(writer: &mut Option<JoinHandle<io::Result<()>>>) -> Option<io::Error> {
    let handle = writer.as_mut()?;
    let joined = handle.await;
    *writer = None;
    match joined {
        Ok(Err(error)) => Some(error),
        _ => None,
    }
}

/// Run argv, dispatch decoded lines serially, and supervise all stop conditions.
pub async fn run_transport(
    argv: &[String],
    handler: &mut dyn LineHandler,
    options: TransportOptions,
    cleanup_hook: Option<CleanupHook<'_>>,
) -> TransportOutcome {
    let started = Instant::now();
    let TransportOptions {
        stdin,
        env,
        cwd,
        max_line_bytes,
        timeout_s,
        idle_timeout_s,
        cancel,
        on_spawn,
        cleanup_timeout_s,
        eof_timeout_s,
    } = options;
    let mut cleanup_hook = cleanup_hook;
    let mut run_hook = move || {
        if let Some(hook) = cleanup_hook.take() {
            hook();
        }
    };

    let mut child = match spawn_child(argv, stdin.is_some(), env.as_ref(), cwd.as_deref()) {
        Ok(child) => child,
        Err((code, message)) => {
            run_hook();
            return TransportOutcome {
                spawn_failure: Some(code),
                spawn_failure_message: message,
                duration_s: started.elapsed().as_secs_f64(),
                ..TransportOutcome::default()
            };
        }
    };
    let pid = child.id().unwrap_or(0);
    // Windows can give the ID of an exited leader to another process. The cleanup still kills by this ID, so
    // the ID stays held until the run ends. Take the hold now, while `child` still keeps the process.
    let hold = hold_process(pid);
    track_process_tree(pid);
    // The callback runs its first part here, also while `child` still keeps the process.
    let spawned = on_spawn.map(|callback| callback(pid));
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let stdin_pipe = child.stdin.take();

    let idle = idle_timeout_s.map(seconds);
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            idle,
            idle_deadline: idle.map(|idle| Instant::now() + idle),
            paused_idle: Duration::ZERO,
            ..State::default()
        }),
        activity: Notify::new(),
    });
    let (sender, mut receiver) = mpsc::channel::<Line>(16);
    let mut readers: JoinSet<()> = JoinSet::new();
    readers.spawn(read_stream(
        stdout,
        Stream::Stdout,
        sender.clone(),
        shared.clone(),
        max_line_bytes,
    ));
    readers.spawn(read_stream(
        stderr,
        Stream::Stderr,
        sender,
        shared.clone(),
        max_line_bytes,
    ));
    let mut writer: Option<JoinHandle<io::Result<()>>> = match (stdin, stdin_pipe) {
        (Some(payload), Some(pipe)) => Some(tokio::spawn(write_stdin(pipe, payload))),
        _ => None,
    };
    let (exit_sender, mut exit_receiver) = oneshot::channel();
    let (kill_sender, kill_receiver) = oneshot::channel::<()>();
    tokio::spawn(wait_child(child, exit_sender, kill_receiver));
    // Declared after the kill sender, so that it drops first and the tree still has its leader.
    let mut guard = DropGuard { pid, armed: true };
    let mut leader_exited = false;
    let mut exit_status: Option<io::Result<ExitStatus>> = None;
    let mut cancel_receiver = cancel.as_ref().map(CancelToken::subscribe);
    let spawn_task = spawned.map(tokio::spawn);

    let wall_deadline = timeout_s.map(|value| started + seconds(value));
    let mut dispatcher = std::pin::pin!(dispatch(&mut receiver, handler, &shared));
    let mut dispatcher_done = false;
    let mut stdin_error: Option<io::Error> = None;

    let stop = loop {
        if leader_exited {
            break Stop::Exited;
        }
        if cancel_receiver
            .as_ref()
            .is_some_and(|receiver| *receiver.borrow())
        {
            break Stop::Cancelled;
        }
        if wall_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break Stop::Timeout;
        }
        let idle_deadline = {
            let state = shared.state();
            if state.callback_failed {
                break Stop::ParserFailure;
            }
            if !state.callback_busy && state.queued == 0 {
                state.idle_deadline
            } else {
                None
            }
        };
        let next = match (wall_deadline, idle_deadline) {
            (Some(wall), Some(idle)) => Some(wall.min(idle)),
            (wall, idle) => wall.or(idle),
        };
        tokio::select! {
            received = &mut exit_receiver => {
                exit_status = received.ok();
                leader_exited = true;
            }
            () = wait_for_cancel(&mut cancel_receiver) => {}
            () = async {
                match next {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if idle_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    break Stop::IdleTimeout;
                }
            }
            () = &mut dispatcher, if !dispatcher_done => {
                dispatcher_done = true;
            }
            () = shared.activity.notified() => {}
            error = join_writer(&mut writer), if writer.is_some() => {
                stdin_error = error;
            }
        }
    };

    if stop == Stop::Exited {
        // The leader is gone. Give the pipes a moment to reach end of file while lines still flow.
        let eof = tokio::time::timeout(seconds(eof_timeout_s), async {
            while readers.join_next().await.is_some() {}
        });
        let mut eof = std::pin::pin!(eof);
        loop {
            tokio::select! {
                _ = &mut eof => break,
                () = &mut dispatcher, if !dispatcher_done => dispatcher_done = true,
            }
        }
    }

    // The cleanup kills the tree, lets the dispatcher and the writer finish, and has a deadline.
    if let Some(task) = &spawn_task {
        task.abort();
    }
    let deadline = Instant::now() + seconds(cleanup_timeout_s);
    let mut kill_sender = Some(kill_sender);
    let cleanup = async {
        let stop_process = async {
            if !leader_exited {
                kill_tree_by_parent(pid).await;
            }
            kill_process_tree(pid, TERM_GRACE).await;
            if !leader_exited {
                if let Some(kill) = kill_sender.take() {
                    let _ = kill.send(());
                }
                exit_status = (&mut exit_receiver).await.ok();
                leader_exited = true;
            }
            while readers.join_next().await.is_some() {}
        };
        let drain = async {
            if !dispatcher_done {
                (&mut dispatcher).await;
                dispatcher_done = true;
            }
            if let Some(error) = join_writer(&mut writer).await {
                stdin_error = Some(error);
            }
        };
        tokio::join!(stop_process, drain);
    };
    let incomplete = tokio::time::timeout_at(deadline, cleanup).await.is_err();
    if incomplete {
        tokio::spawn(async move {
            // The task keeps the hold until the kill ends.
            let _hold = hold;
            force_kill_process_tree(pid).await;
        });
        if let Some(kill) = kill_sender.take() {
            let _ = kill.send(());
        }
        readers.abort_all();
        if let Some(handle) = writer.take() {
            handle.abort();
        }
    }
    guard.armed = false;
    drop(kill_sender);
    run_hook();

    let state = shared.state();
    TransportOutcome {
        stop_cause: stop.cause(),
        returncode: exit_status
            .and_then(Result::ok)
            .as_ref()
            .and_then(return_code),
        stderr_tail: String::from_utf8_lossy(&state.stderr_tail).into_owned(),
        spawn_failure: None,
        spawn_failure_message: String::new(),
        stdin_failure: stdin_error.is_some(),
        stdin_failure_message: stdin_error
            .map(|error| format!("{}: {}", exception_name(&error), io_message(&error)))
            .unwrap_or_default(),
        parser_failure_message: state.parser_failure_message.clone(),
        line_too_long: state.line_too_long,
        cleanup_incomplete: incomplete,
        duration_s: started.elapsed().as_secs_f64(),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    /// A unique temporary folder that is removed on drop.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            let name = format!(
                "refract-agent-cli-test-{}-{nanos}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The Python interpreter for the fake CLIs: `REFRACT_TEST_PYTHON`, then `python3`, then `python`.
    pub fn python() -> &'static str {
        static PYTHON: OnceLock<String> = OnceLock::new();
        PYTHON.get_or_init(|| {
            let mut candidates = Vec::new();
            if let Ok(configured) = std::env::var("REFRACT_TEST_PYTHON") {
                candidates.push(configured);
            }
            let path = crate::platform::process_path();
            for name in ["python3", "python"] {
                if let Some(found) = crate::platform::which(name, &path) {
                    candidates.push(found.to_string_lossy().into_owned());
                }
            }
            // Ask the interpreter for its own path. On Windows a Store alias or a launcher stub starts the
            // real interpreter as a child, and a job object that holds only the stub misses that child.
            candidates
                .into_iter()
                .find_map(|candidate| {
                    let output = std::process::Command::new(&candidate)
                        .args(["-c", "import sys; print(sys.executable)"])
                        .output()
                        .ok()
                        .filter(|output| output.status.success())?;
                    let reported = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    Some(if Path::new(&reported).is_file() {
                        reported
                    } else {
                        candidate
                    })
                })
                .expect("no working Python interpreter: set REFRACT_TEST_PYTHON")
        })
    }

    pub fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../server/tests/fixtures")
    }

    pub fn fake_cli(name: &str) -> PathBuf {
        fixtures().join("fake_cli").join(format!("{name}.py"))
    }

    /// Install a launcher that runs `python script args...` plus the caller arguments and sets
    /// `FAKE_CLI_NAME`. On Windows it is an npm-style `.cmd` and `.ps1` pair, so the tests run
    /// through `prepare_command`.
    pub fn install_launcher(bin_dir: &Path, name: &str, script: &Path, args: &[String]) -> PathBuf {
        let mut tokens = vec![python().to_string(), script.to_string_lossy().into_owned()];
        tokens.extend(args.iter().cloned());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fixed: Vec<String> = tokens
                .iter()
                .map(|token| format!("'{}'", token.replace('\'', "'\\''")))
                .collect();
            let launcher = bin_dir.join(name);
            std::fs::write(
                &launcher,
                format!(
                    "#!/bin/sh\nFAKE_CLI_NAME='{name}' exec {} \"$@\"\n",
                    fixed.join(" ")
                ),
            )
            .unwrap();
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
            launcher
        }
        #[cfg(not(unix))]
        {
            fn ps_literal(token: &str) -> String {
                format!("'{}'", token.replace('\'', "''"))
            }
            let fixed: Vec<String> = tokens.iter().map(|token| ps_literal(token)).collect();
            std::fs::write(
                bin_dir.join(format!("{name}.ps1")),
                format!(
                    "$env:FAKE_CLI_NAME = {}\n& {} @args\nexit $LASTEXITCODE\n",
                    ps_literal(name),
                    fixed.join(" ")
                ),
            )
            .unwrap();
            let batch: Vec<String> = tokens.iter().map(|token| format!("\"{token}\"")).collect();
            let launcher = bin_dir.join(format!("{name}.cmd"));
            std::fs::write(
                &launcher,
                format!(
                    "@set \"FAKE_CLI_NAME={name}\"\r\n@{} %*\r\n",
                    batch.join(" ")
                ),
            )
            .unwrap();
            launcher
        }
    }

    /// True while the process exists. A zombie counts as gone.
    pub fn process_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            let output = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
            !state.is_empty() && !state.starts_with('Z')
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).contains(&format!("\",\"{pid}\","))
        }
    }

    /// Poll until `check` is true or `limit` passes. Return the last value of `check`.
    pub fn wait_until(limit: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if check() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// SHA-256 as lowercase hex. The fake `echo_stdin` CLI prints this digest.
    pub fn sha256_hex(data: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut state: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut message = data.to_vec();
        message.push(0x80);
        while message.len() % 64 != 56 {
            message.push(0);
        }
        message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
        for block in message.chunks(64) {
            let mut w = [0u32; 64];
            for (index, word) in block.chunks(4).enumerate() {
                w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for index in 16..64 {
                let s0 = w[index - 15].rotate_right(7)
                    ^ w[index - 15].rotate_right(18)
                    ^ (w[index - 15] >> 3);
                let s1 = w[index - 2].rotate_right(17)
                    ^ w[index - 2].rotate_right(19)
                    ^ (w[index - 2] >> 10);
                w[index] = w[index - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[index - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
            for index in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let t1 = h
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[index])
                    .wrapping_add(w[index]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                *slot = slot.wrapping_add(value);
            }
        }
        state.iter().map(|word| format!("{word:08x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{TempDir, fake_cli, process_alive, python, sha256_hex, wait_until};
    use super::*;

    type Lines = Arc<Mutex<Vec<(Stream, String)>>>;

    fn collector() -> (impl LineHandler, Lines) {
        let lines: Lines = Arc::default();
        let sink = lines.clone();
        let handler =
            move |stream: Stream, line: String| -> BoxFuture<'static, Result<(), ParserFailure>> {
                sink.lock().unwrap().push((stream, line));
                Box::pin(async { Ok(()) })
            };
        (handler, lines)
    }

    fn command(script: &str, extra: &[&str]) -> Vec<String> {
        let mut argv = vec![
            python().to_string(),
            fake_cli(script).to_string_lossy().into_owned(),
        ];
        argv.extend(extra.iter().map(|value| value.to_string()));
        argv
    }

    fn stdout_lines(lines: &Lines) -> Vec<String> {
        let guard = lines.lock().unwrap();
        guard
            .iter()
            .filter(|(stream, _)| *stream == Stream::Stdout)
            .map(|(_, line)| line.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_missing_executable_is_a_missing_cli_spawn_failure() {
        let (mut handler, _) = collector();
        let argv = vec!["refract-agent-cli-no-such-executable".to_string()];
        let outcome = run_transport(&argv, &mut handler, TransportOptions::default(), None).await;
        assert_eq!(outcome.spawn_failure, Some(ErrorCode::MissingCli));
        assert!(!outcome.spawn_failure_message.is_empty());
        assert!(
            !outcome.spawn_failure_message.contains("os error"),
            "{}",
            outcome.spawn_failure_message
        );
        assert_eq!(outcome.returncode, None);
    }

    #[tokio::test]
    async fn a_failed_spawn_still_runs_the_cleanup_hook() {
        let (mut handler, _) = collector();
        let ran = Arc::new(Mutex::new(0));
        let flag = ran.clone();
        let hook: CleanupHook<'_> = Box::new(move || *flag.lock().unwrap() += 1);
        let argv = vec!["refract-agent-cli-no-such-executable".to_string()];
        run_transport(&argv, &mut handler, TransportOptions::default(), Some(hook)).await;
        assert_eq!(*ran.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn stdout_and_stderr_lines_both_reach_the_handler() {
        let (mut handler, lines) = collector();
        let outcome = run_transport(
            &command("emit_both", &[]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        assert_eq!(outcome.stop_cause, StopCause::Exited);
        assert_eq!(outcome.returncode, Some(0));
        let seen = lines.lock().unwrap().clone();
        assert!(
            seen.contains(&(Stream::Stdout, "out-line".to_string())),
            "{seen:?}"
        );
        assert!(
            seen.contains(&(Stream::Stderr, "err-line".to_string())),
            "{seen:?}"
        );
        assert_eq!(outcome.stderr_tail.trim(), "err-line");
        assert_eq!(outcome.spawn_failure, None);
        assert!(!outcome.cleanup_incomplete);
    }

    #[tokio::test]
    async fn a_nonzero_exit_status_is_reported() {
        let (mut handler, lines) = collector();
        let outcome = run_transport(
            &command("exit_status", &[]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        assert_eq!(outcome.returncode, Some(3));
        assert_eq!(stdout_lines(&lines), ["failing"]);
    }

    #[tokio::test]
    async fn non_utf8_output_is_decoded_with_replacement_characters() {
        let (mut handler, lines) = collector();
        run_transport(
            &command("non_utf8", &[]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        assert_eq!(stdout_lines(&lines), ["\u{fffd}ok"]);
    }

    #[tokio::test]
    async fn a_line_above_the_limit_is_discarded_and_flagged() {
        let (mut handler, lines) = collector();
        let options = TransportOptions {
            max_line_bytes: 1024 * 1024,
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("long_line", &[]), &mut handler, options, None).await;
        assert!(outcome.line_too_long);
        assert!(stdout_lines(&lines).is_empty());
        assert_eq!(outcome.returncode, Some(0));
    }

    #[tokio::test]
    async fn a_long_line_under_the_limit_arrives_whole() {
        let (mut handler, lines) = collector();
        let outcome = run_transport(
            &command("long_line", &[]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        assert!(!outcome.line_too_long);
        let seen = stdout_lines(&lines);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].len(), 2 * 1024 * 1024);
    }

    #[tokio::test]
    async fn many_lines_arrive_in_order_through_the_bounded_queue() {
        let (mut handler, lines) = collector();
        let outcome = run_transport(
            &command("many_lines", &["20000"]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        let seen = stdout_lines(&lines);
        assert_eq!(seen.len(), 20_000);
        assert_eq!(seen[0], format!("line-{:06}-{}", 0, "x".repeat(40)));
        assert_eq!(
            seen[19_999],
            format!("line-{:06}-{}", 19_999, "x".repeat(40))
        );
        assert_eq!(outcome.returncode, Some(0));
    }

    #[tokio::test]
    async fn stdin_reaches_the_process_whole() {
        let payload: Vec<u8> = (0..(3 * 1024 * 1024))
            .map(|index| (index % 251) as u8)
            .collect();
        let (mut handler, lines) = collector();
        let options = TransportOptions {
            stdin: Some(payload.clone()),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("echo_stdin", &[]), &mut handler, options, None).await;
        assert_eq!(
            stdout_lines(&lines),
            [payload.len().to_string(), sha256_hex(&payload)]
        );
        assert!(!outcome.stdin_failure);
    }

    #[tokio::test]
    async fn a_process_that_ignores_a_large_stdin_is_a_stdin_failure() {
        let (mut handler, _) = collector();
        let options = TransportOptions {
            stdin: Some(vec![b'x'; 8 * 1024 * 1024]),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("exit_now", &[]), &mut handler, options, None).await;
        assert!(outcome.stdin_failure, "{outcome:?}");
        assert!(!outcome.stdin_failure_message.is_empty());
        assert_eq!(outcome.returncode, Some(0));
    }

    #[tokio::test]
    async fn the_wall_clock_timeout_stops_a_sleeping_process() {
        let (mut handler, lines) = collector();
        let options = TransportOptions {
            timeout_s: Some(0.7),
            ..TransportOptions::default()
        };
        let started = Instant::now();
        let outcome = run_transport(&command("sleeper", &[]), &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::Timeout);
        assert_eq!(stdout_lines(&lines), ["tick"]);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(
            outcome.returncode.is_some_and(|code| code != 0),
            "{outcome:?}"
        );
        assert!(!outcome.cleanup_incomplete);
    }

    #[tokio::test]
    async fn the_idle_timeout_stops_a_silent_process() {
        let (mut handler, lines) = collector();
        let options = TransportOptions {
            idle_timeout_s: Some(0.7),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("sleeper", &[]), &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::IdleTimeout);
        assert_eq!(stdout_lines(&lines), ["tick"]);
    }

    #[tokio::test]
    async fn the_idle_timer_does_not_run_while_the_handler_works() {
        let seen = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let sink = seen.clone();
        let mut handler = move |_stream: Stream,
                                _line: String|
              -> BoxFuture<'static, Result<(), ParserFailure>> {
            let sink = sink.clone();
            Box::pin(async move {
                sink.lock().unwrap().push(Instant::now());
                tokio::time::sleep(Duration::from_millis(1500)).await;
                sink.lock().unwrap().push(Instant::now());
                Ok(())
            })
        };
        let options = TransportOptions {
            idle_timeout_s: Some(0.6),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("sleeper", &[]), &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::IdleTimeout);
        let times = seen.lock().unwrap().clone();
        assert_eq!(
            times.len(),
            2,
            "the slow handler must finish before the idle stop"
        );
        assert!(outcome.duration_s >= 1.5 + 0.3, "{}", outcome.duration_s);
    }

    #[tokio::test]
    async fn the_cancel_token_stops_the_process() {
        let cancel = CancelToken::new();
        let trigger = cancel.clone();
        let mut handler = move |_stream: Stream,
                                _line: String|
              -> BoxFuture<'static, Result<(), ParserFailure>> {
            let trigger = trigger.clone();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                trigger.cancel();
                Ok(())
            })
        };
        let options = TransportOptions {
            cancel: Some(cancel),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("sleeper", &[]), &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::Cancelled);
        assert!(
            outcome.returncode.is_some_and(|code| code != 0),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn a_token_that_is_already_set_stops_the_run_at_once() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let (mut handler, _) = collector();
        let options = TransportOptions {
            cancel: Some(cancel),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&command("sleeper", &[]), &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::Cancelled);
    }

    #[tokio::test]
    async fn a_parser_failure_stops_the_run_and_keeps_its_message() {
        let mut handler =
            |_stream: Stream, _line: String| -> BoxFuture<'static, Result<(), ParserFailure>> {
                Box::pin(async { Err(ParserFailure("boom".into())) })
            };
        let outcome = run_transport(
            &command("sleeper", &[]),
            &mut handler,
            TransportOptions::default(),
            None,
        )
        .await;
        assert_eq!(outcome.parser_failure_message, "boom");
        assert!(outcome.duration_s < 20.0);
    }

    #[tokio::test]
    async fn on_spawn_gets_the_process_id() {
        let (mut handler, _) = collector();
        let pid = Arc::new(Mutex::new(0u32));
        let slot = pid.clone();
        let on_spawn: SpawnCallback = Box::new(move |process_id| {
            *slot.lock().unwrap() = process_id;
            Box::pin(async {})
        });
        let options = TransportOptions {
            on_spawn: Some(on_spawn),
            ..TransportOptions::default()
        };
        run_transport(&command("exit_now", &[]), &mut handler, options, None).await;
        assert!(*pid.lock().unwrap() > 0);
    }

    #[tokio::test]
    async fn the_cleanup_hook_runs_once_after_the_process_is_gone() {
        let (mut handler, _) = collector();
        let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let record = calls.clone();
        let hook: CleanupHook<'_> = Box::new(move || record.lock().unwrap().push("hook"));
        run_transport(
            &command("exit_status", &[]),
            &mut handler,
            TransportOptions::default(),
            Some(hook),
        )
        .await;
        assert_eq!(*calls.lock().unwrap(), ["hook"]);
    }

    #[tokio::test]
    async fn the_cwd_and_env_overlay_reach_the_process() {
        let dir = TempDir::new();
        let (mut handler, lines) = collector();
        let script = "import os, sys; print(os.getcwd()); print(os.environ['REFRACT_AGENT_CLI_TEST']); print(os.environ.get('PATH') is not None)";
        let argv = vec![python().to_string(), "-c".to_string(), script.to_string()];
        let options = TransportOptions {
            cwd: Some(dir.path().to_path_buf()),
            env: Some(BTreeMap::from([(
                "REFRACT_AGENT_CLI_TEST".to_string(),
                "overlay".to_string(),
            )])),
            ..TransportOptions::default()
        };
        run_transport(&argv, &mut handler, options, None).await;
        let seen = stdout_lines(&lines);
        assert_eq!(seen[1], "overlay");
        assert_eq!(seen[2], "True");
        let reported = std::fs::canonicalize(&seen[0]).unwrap();
        assert_eq!(reported, std::fs::canonicalize(dir.path()).unwrap());
    }

    #[tokio::test]
    async fn the_whole_process_tree_dies_when_the_run_times_out() {
        let dir = TempDir::new();
        let pid_file = dir.path().join("grandchild.pid");
        let (mut handler, lines) = collector();
        let options = TransportOptions {
            timeout_s: Some(3.0),
            ..TransportOptions::default()
        };
        let argv = command("spawn_and_sleep", &[&pid_file.to_string_lossy()]);
        let outcome = run_transport(&argv, &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::Timeout);
        assert_eq!(stdout_lines(&lines), ["ready"]);
        let grandchild: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            wait_until(Duration::from_secs(10), || !process_alive(grandchild)),
            "grandchild {grandchild} lives"
        );
    }

    #[tokio::test]
    async fn dropping_the_run_kills_the_process_tree() {
        let dir = TempDir::new();
        let pid_file = dir.path().join("grandchild.pid");
        let (mut handler, lines) = collector();
        let argv = command("spawn_and_sleep", &[&pid_file.to_string_lossy()]);
        tokio::select! {
            outcome = run_transport(&argv, &mut handler, TransportOptions::default(), None) => {
                panic!("the run ended: {outcome:?}")
            }
            () = async {
                while stdout_lines(&lines).is_empty() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => {}
        }
        let grandchild: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            wait_until(Duration::from_secs(10), || !process_alive(grandchild)),
            "grandchild {grandchild} lives"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn the_leader_pid_stays_reserved_until_the_run_ends() {
        let (mut handler, _) = collector();
        let pid = Arc::new(Mutex::new(0u32));
        let slot = pid.clone();
        let on_spawn: SpawnCallback = Box::new(move |process_id| {
            *slot.lock().unwrap() = process_id;
            Box::pin(async {})
        });
        let options = TransportOptions {
            on_spawn: Some(on_spawn),
            ..TransportOptions::default()
        };
        let mut reserved = false;
        let hook: CleanupHook<'_> = Box::new(|| {
            // The leader is reaped here. Its process object, and so its ID, lives only while a handle is open.
            std::thread::sleep(Duration::from_millis(200));
            reserved = crate::platform::hold_process(*pid.lock().unwrap()).is_some();
        });
        run_transport(&command("exit_now", &[]), &mut handler, options, Some(hook)).await;
        assert!(
            reserved,
            "Windows can give the leader ID to another process"
        );
    }

    /// A Store (MSIX) `pwsh` puts its children outside the Job Object of the run.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_timeout_kills_a_child_of_pwsh() {
        let Some(pwsh) = crate::platform::which("pwsh", &crate::platform::process_path()) else {
            assert!(std::env::var_os("CI").is_none(), "no pwsh on PATH");
            eprintln!("skipped: no pwsh on PATH");
            return;
        };
        let dir = TempDir::new();
        let pid_file = dir.path().join("child.pid");
        let script = format!(
            "& '{}' -c 'import os, sys, time; open(sys.argv[1], \"w\").write(str(os.getpid())); time.sleep(60)' '{}'",
            python(),
            pid_file.display()
        );
        let argv = vec![
            pwsh.to_string_lossy().into_owned(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            script,
        ];
        let (mut handler, _) = collector();
        let options = TransportOptions {
            timeout_s: Some(10.0),
            ..TransportOptions::default()
        };
        let outcome = run_transport(&argv, &mut handler, options, None).await;
        assert_eq!(outcome.stop_cause, StopCause::Timeout);
        let child: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone = wait_until(Duration::from_secs(10), || !process_alive(child));
        if !gone {
            crate::platform::force_kill_process_tree(child).await;
        }
        assert!(gone, "child {child} of pwsh lives");
    }

    #[tokio::test]
    async fn a_grandchild_that_keeps_the_pipes_open_does_not_hold_the_run() {
        let dir = TempDir::new();
        let pid_file = dir.path().join("grandchild.pid");
        let (mut handler, lines) = collector();
        let started = Instant::now();
        let argv = command("grandchild", &[&pid_file.to_string_lossy()]);
        let outcome = run_transport(&argv, &mut handler, TransportOptions::default(), None).await;
        assert_eq!(outcome.stop_cause, StopCause::Exited);
        assert_eq!(outcome.returncode, Some(0));
        assert_eq!(stdout_lines(&lines), ["parent-done"]);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
        let grandchild: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            wait_until(Duration::from_secs(10), || !process_alive(grandchild)),
            "grandchild {grandchild} lives"
        );
    }

    #[test]
    fn cancel_tokens_share_one_signal_between_clones() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!clone.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
    }
}
