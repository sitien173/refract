//! Port of `coding_agent_cli/api.py`: the public entry points `run`, `stream`, and `check`.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::driver::{self, CliDriver, RequestError, RunOptions};
use crate::events::Event;
use crate::registry::DriverRegistry;
use crate::transport::{CancelToken, SpawnCallback};
use crate::types::{Capabilities, ErrorCode, Request, RunResult};

/// The size of the queue between a running stream and its reader.
pub const STREAM_QUEUE_SIZE: usize = 256;

/// How long `EventStream::close` waits for the run to end.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(12);

static DEFAULT_REGISTRY: LazyLock<DriverRegistry> = LazyLock::new(DriverRegistry::new);

fn registry_or_default(registry: Option<&DriverRegistry>) -> &DriverRegistry {
    registry.unwrap_or(&DEFAULT_REGISTRY)
}

/// Python raises `KeyError` for an unknown driver. This port returns a `RequestError`.
fn lookup(registry: &DriverRegistry, name: &str) -> Result<Arc<dyn CliDriver>, RequestError> {
    registry.get(name).ok_or_else(|| {
        RequestError::new(
            ErrorCode::InvalidArgs,
            format!("unknown driver {}", crate::args::py_repr(name)),
        )
    })
}

/// Run one request on the driver that `request.driver` names.
pub async fn run(
    request: Request,
    registry: Option<&DriverRegistry>,
) -> Result<RunResult, RequestError> {
    run_with(request, RunOptions::default(), registry).await
}

/// Run one request with the event, cancel, and spawn hooks of `options`.
pub async fn run_with(
    request: Request,
    options: RunOptions,
    registry: Option<&DriverRegistry>,
) -> Result<RunResult, RequestError> {
    let driver = lookup(registry_or_default(registry), &request.driver)?;
    Ok(driver::run(driver.as_ref(), &request, options).await)
}

/// The events of one run, read one at a time. The run starts at the first read.
pub struct EventStream {
    request: Option<Request>,
    registry: Option<DriverRegistry>,
    cancel: CancelToken,
    on_spawn: Option<SpawnCallback>,
    receiver: Option<mpsc::Receiver<Event>>,
    task: Option<JoinHandle<Result<RunResult, RequestError>>>,
    finished: bool,
}

impl EventStream {
    /// Use `cancel` to stop the run. Call it before the first read.
    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Call `on_spawn` with the process ID after the spawn. Call it before the first read.
    pub fn with_on_spawn(mut self, on_spawn: SpawnCallback) -> Self {
        self.on_spawn = Some(on_spawn);
        self
    }

    fn start(&mut self) {
        if self.task.is_some() || self.finished {
            return;
        }
        let Some(request) = self.request.take() else {
            return;
        };
        let (sender, receiver) = mpsc::channel(STREAM_QUEUE_SIZE);
        self.receiver = Some(receiver);
        let registry = self.registry.take();
        let options = RunOptions {
            on_event: Some(Box::new(move |event| {
                let sender = sender.clone();
                Box::pin(async move {
                    // A send fails only after the reader has gone. The run then drops the event.
                    let _ = sender.send(event).await;
                })
            })),
            cancel: Some(self.cancel.clone()),
            on_spawn: self.on_spawn.take(),
        };
        self.task = Some(tokio::spawn(async move {
            run_with(request, options, registry.as_ref()).await
        }));
    }

    /// The next event, or `None` after the last one. A failed lookup of the driver is an error.
    pub async fn next(&mut self) -> Result<Option<Event>, RequestError> {
        if self.finished {
            return Ok(None);
        }
        self.start();
        let received = match self.receiver.as_mut() {
            Some(receiver) => receiver.recv().await,
            None => None,
        };
        if let Some(event) = received {
            return Ok(Some(event));
        }
        self.finished = true;
        self.receiver = None;
        match self.task.take() {
            Some(task) => match task.await {
                Ok(Err(error)) => Err(error),
                _ => Ok(None),
            },
            None => Ok(None),
        }
    }

    /// Stop the run and wait for its cleanup. The reader gets no more events.
    pub async fn close(&mut self) {
        self.finished = true;
        self.receiver = None;
        self.request = None;
        self.cancel.cancel();
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(CLOSE_TIMEOUT, &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        // The run notices the cancel, ends its process tree, and then stops. The task is detached.
        if self.task.is_some() {
            self.cancel.cancel();
        }
    }
}

/// Start a run and return its events. Nothing starts before the first read.
pub fn stream(request: Request, registry: Option<&DriverRegistry>) -> EventStream {
    EventStream {
        request: Some(request),
        registry: registry.cloned(),
        cancel: CancelToken::new(),
        on_spawn: None,
        receiver: None,
        task: None,
        finished: false,
    }
}

/// Check whether the backend CLI works on this machine. An unknown backend is unavailable.
pub async fn check(backend: &str, registry: Option<&DriverRegistry>) -> Capabilities {
    check_with(backend, None, None, false, registry).await
}

/// Like `check`, with an executable name, an environment overlay, and a cache refresh.
pub async fn check_with(
    backend: &str,
    executable: Option<&str>,
    env: Option<&BTreeMap<String, String>>,
    refresh: bool,
    registry: Option<&DriverRegistry>,
) -> Capabilities {
    match lookup(registry_or_default(registry), backend) {
        Ok(driver) => driver::check(driver.as_ref(), executable, env, refresh).await,
        Err(_) => Capabilities::unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::test_support::TempDir;
    use crate::types::{ErrorCode, Outcome};

    fn missing_cwd_request(driver: &str) -> (TempDir, Request) {
        let dir = TempDir::new();
        let request = Request::new(driver, "p", dir.path().join("missing"));
        (dir, request)
    }

    #[tokio::test]
    async fn an_unknown_driver_is_a_request_error() {
        let (_dir, request) = missing_cwd_request("nope");
        let error = run(request, None).await.unwrap_err();
        assert_eq!(
            error,
            RequestError::new(ErrorCode::InvalidArgs, "unknown driver 'nope'")
        );
    }

    #[tokio::test]
    async fn the_default_registry_holds_the_four_built_in_drivers() {
        for name in ["agy", "claude", "codex", "pi"] {
            let (_dir, request) = missing_cwd_request(name);
            let result = run(request, None).await.unwrap();
            assert_eq!(result.outcome, Outcome::RequestFatal, "{name}");
            assert_eq!(
                result.error.map(|error| error.code),
                Some(ErrorCode::BadCwd),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_given_registry_replaces_the_default_one() {
        let registry = DriverRegistry::without_builtins();
        let (_dir, request) = missing_cwd_request("claude");
        let error = run(request, Some(&registry)).await.unwrap_err();
        assert_eq!(error.message, "unknown driver 'claude'");
    }

    #[tokio::test]
    async fn a_stream_yields_the_events_and_ends_after_run_completed() {
        let (_dir, request) = missing_cwd_request("claude");
        let mut events = stream(request, None);
        let first = events.next().await.unwrap().expect("one event");
        assert_eq!(first.kind(), "run.completed");
        assert_eq!(first.sequence(), 1);
        assert!(events.next().await.unwrap().is_none());
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_stream_of_an_unknown_driver_fails_on_the_first_read() {
        let (_dir, request) = missing_cwd_request("nope");
        let mut events = stream(request, None);
        let error = events.next().await.unwrap_err();
        assert_eq!(error.message, "unknown driver 'nope'");
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_closed_stream_that_never_started_ends_at_once() {
        let (_dir, request) = missing_cwd_request("claude");
        let mut events = stream(request, None);
        events.close().await;
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn check_of_an_unknown_driver_is_unavailable() {
        assert_eq!(check("nope", None).await, Capabilities::unavailable());
    }
}
