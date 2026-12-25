//! Cancel by compare-and-set. A terminal job is never
//! overwritten.

use std::sync::{Arc, Mutex};

use refract_agent_cli::transport::BoxFuture;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::models::{ApiError, ErrorCode, LIST_JOB_ID_ACTION, UNKNOWN_JOB_MESSAGE};
use crate::runner::api_error;
use crate::scheduling::asks::AskRegistry;
use crate::scheduling::hub::Hub;
use crate::scheduling::scheduler::ProjectScheduler;
use crate::store::Database;
use crate::store::jobs::FinishJob;

/// The next action after a cancel of a host job.
pub const HOST_STOP_ACTION: &str =
    "Stop the agent of this job in the host; the daemon cannot stop it.";

/// How a cancel ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelStatus {
    Terminated,
    Requested,
    AlreadyTerminal,
}

impl CancelStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            CancelStatus::Terminated => "terminated",
            CancelStatus::Requested => "requested",
            CancelStatus::AlreadyTerminal => "already_terminal",
        }
    }
}

/// Sends the notifications of one job. The runtime gives its own notifier.
pub type NotifyFn = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct Canceller {
    database: Arc<Database>,
    scheduler: Arc<ProjectScheduler>,
    hub: Arc<Hub>,
    asks: Arc<AskRegistry>,
    notify: NotifyFn,
    /// Queued-cancel completions detached from their caller, so a cancelled caller still publishes `terminal`.
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Canceller {
    pub fn new(
        database: Arc<Database>,
        scheduler: Arc<ProjectScheduler>,
        hub: Arc<Hub>,
        asks: Arc<AskRegistry>,
        notify: NotifyFn,
    ) -> Arc<Self> {
        Arc::new(Self {
            database,
            scheduler,
            hub,
            asks,
            notify,
            tasks: Mutex::new(Vec::new()),
        })
    }

    pub async fn cancel_job(self: &Arc<Self>, job_id: &str) -> Result<CancelStatus, ApiError> {
        self.asks.revoke_token(job_id);
        let job = self.database.job(job_id).await.map_err(api_error)?;
        let Some(job) = job else {
            return Err(ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE)
                .with_next_action(LIST_JOB_ID_ACTION));
        };
        match job.state.as_str() {
            "queued" => {
                // The write, the CAS-loss signal, and the follow-up run detached, so a cancelled caller loses
                // none of them.
                let (sender, receiver) = oneshot::channel();
                let canceller = self.clone();
                let id = job_id.to_owned();
                let handle = tokio::spawn(async move {
                    let status = canceller.cancel_queued(&id).await;
                    if let Err(error) = &status {
                        tracing::error!(
                            event = "cancel.task_failed",
                            job_id = id.as_str(),
                            error = %error,
                            "Detached cancel failed"
                        );
                    }
                    let _ = sender.send(status);
                });
                {
                    let mut tasks = self
                        .tasks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    tasks.retain(|task| !task.is_finished());
                    tasks.push(handle);
                }
                receiver.await.unwrap_or_else(|_| {
                    Err(ApiError::internal(
                        "The cancel task ended without a result.",
                    ))
                })
            }
            "running" => {
                self.scheduler.cancel(job_id);
                Ok(CancelStatus::Requested)
            }
            _ => Ok(CancelStatus::AlreadyTerminal),
        }
    }

    /// The queued-only terminal compare-and-set and its follow-up. Return the final status.
    ///
    /// On a win, release the slot, notify, then publish `terminal`. On a loss, a runner started the job between the
    /// read of the caller and the compare-and-set, so signal the running dispatch here.
    async fn cancel_queued(&self, job_id: &str) -> Result<CancelStatus, ApiError> {
        let finish = FinishJob {
            queued_only: true,
            ..FinishJob::default()
        };
        let won = self
            .database
            .finish_job(job_id, "cancelled", finish)
            .await
            .map_err(api_error)?;
        if !won {
            let job = self.database.job(job_id).await.map_err(api_error)?;
            if job.is_some_and(|job| job.state.as_str() == "running") {
                self.scheduler.cancel(job_id);
                return Ok(CancelStatus::Requested);
            }
            return Ok(CancelStatus::AlreadyTerminal);
        }
        // Wake a dispatch that still waits on its session lock, then free its slot.
        self.scheduler.cancel(job_id);
        self.scheduler.complete(job_id);
        (self.notify)(job_id.to_owned()).await;
        self.hub.publish(job_id, "terminal");
        Ok(CancelStatus::Terminated)
    }

    pub async fn drain(&self) {
        let handles: Vec<JoinHandle<()>> = std::mem::take(
            &mut *self
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for handle in handles {
            let _ = handle.await;
        }
    }
}

#[cfg(test)]
mod tests {
    //! The cancel race cases. A parked writer holds the
    //! compare-and-set while the test changes the state around it.

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::runner::test_support::{capture_logs, events_named};
    use crate::runtime::test_support::{eventually, park_writer};
    use crate::scheduling::scheduler::CancelEvent;
    use crate::store::testing::{add_job, db_with_project};

    struct Fixture {
        canceller: Arc<Canceller>,
        database: Arc<Database>,
        scheduler: Arc<ProjectScheduler>,
        hub: Arc<Hub>,
        cancels: Arc<Mutex<Vec<CancelEvent>>>,
        notices: Arc<AtomicUsize>,
        _dir: tempfile::TempDir,
    }

    /// A queued job whose dispatch has started in a running scheduler.
    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let database = Arc::new(db_with_project(&dir).await);
        add_job(&database, "job-1").await;
        let hub = Hub::new();
        let cancels: Arc<Mutex<Vec<CancelEvent>>> = Arc::default();
        let recorded = cancels.clone();
        let scheduler = ProjectScheduler::new(
            2,
            Arc::new(move |_, cancel| {
                recorded.lock().unwrap().push(cancel.clone());
                Box::pin(async move { cancel.wait_async().await })
            }),
            None,
        )
        .unwrap();
        scheduler.start().await;
        scheduler.enqueue("job-1", None);
        let notices = Arc::new(AtomicUsize::new(0));
        let counter = notices.clone();
        let canceller = Canceller::new(
            database.clone(),
            scheduler.clone(),
            hub.clone(),
            AskRegistry::new(database.clone(), hub.clone()),
            Arc::new(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            }),
        );
        eventually(|| async { cancels.lock().unwrap().len() == 1 }).await;
        Fixture {
            canceller,
            database,
            scheduler,
            hub,
            cancels,
            notices,
            _dir: dir,
        }
    }

    async fn state(fixture: &Fixture) -> String {
        fixture
            .database
            .job("job-1")
            .await
            .unwrap()
            .unwrap()
            .state
            .to_string()
    }

    /// Start the job in the store behind the parked write, so the cancel reads it as queued and then loses the
    /// compare-and-set.
    async fn runner_wins(fixture: &Fixture) -> crate::runtime::test_support::ParkedWriter {
        let parked = park_writer(&fixture.database).await;
        let database = fixture.database.clone();
        tokio::spawn(async move { database.start_job("job-1").await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        parked
    }

    #[tokio::test]
    async fn a_queued_cancel_that_loses_to_the_runner_start_signals_the_running_dispatch() {
        let fixture = fixture().await;
        let signals = fixture.hub.subscribe(["job-1"]);
        let parked = runner_wins(&fixture).await;
        let canceller = fixture.canceller.clone();
        let cancel = tokio::spawn(async move { canceller.cancel_job("job-1").await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        parked.release();
        assert_eq!(cancel.await.unwrap().unwrap(), CancelStatus::Requested);
        assert_eq!(state(&fixture).await, "running");
        assert!(fixture.cancels.lock().unwrap()[0].is_set());
        assert!(signals.drain().is_empty());
        assert_eq!(fixture.notices.load(Ordering::SeqCst), 0);
        fixture.scheduler.close().await;
    }

    #[tokio::test]
    async fn a_cancelled_caller_still_signals_the_dispatch_when_the_runner_wins_the_start() {
        let fixture = fixture().await;
        let parked = runner_wins(&fixture).await;
        let canceller = fixture.canceller.clone();
        let caller = tokio::spawn(async move { canceller.cancel_job("job-1").await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        caller.abort();
        let _ = caller.await;
        parked.release();
        fixture.canceller.drain().await;
        assert_eq!(state(&fixture).await, "running");
        assert!(fixture.cancels.lock().unwrap()[0].is_set());
        fixture.scheduler.close().await;
    }

    #[tokio::test]
    async fn terminal_is_published_when_the_cancel_caller_is_dropped_after_the_write_was_queued() {
        let fixture = fixture().await;
        let signals = fixture.hub.subscribe(["job-1"]);
        let parked = park_writer(&fixture.database).await;
        let canceller = fixture.canceller.clone();
        let caller = tokio::spawn(async move { canceller.cancel_job("job-1").await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        caller.abort();
        let _ = caller.await;
        parked.release();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                signals.wait(Some(Duration::from_secs(1))).await;
                if signals.drain().iter().any(|signal| signal.1 == "terminal") {
                    break;
                }
            }
        })
        .await
        .expect("the terminal signal");
        assert_eq!(state(&fixture).await, "cancelled");
        assert_eq!(fixture.notices.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.scheduler.current_count(), 0);
        fixture.scheduler.close().await;
    }

    #[tokio::test]
    async fn a_failure_of_a_detached_cancel_is_logged_once() {
        let (_guard, events) = capture_logs();
        let fixture = fixture().await;
        fixture
            .database
            .write(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER fail_cancel BEFORE UPDATE OF state ON jobs WHEN NEW.state='cancelled' \
                     BEGIN SELECT RAISE(FAIL, 'boom'); END",
                )
            })
            .await
            .unwrap();
        let parked = park_writer(&fixture.database).await;
        let canceller = fixture.canceller.clone();
        let caller = tokio::spawn(async move { canceller.cancel_job("job-1").await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        caller.abort();
        let _ = caller.await;
        parked.release();
        fixture.canceller.drain().await;
        let failed = events_named(&events, "cancel.task_failed");
        assert_eq!(failed.len(), 1);
        assert!(failed[0].field("error").contains("boom"));
        fixture.scheduler.close().await;
    }
}
