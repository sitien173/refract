//! Port of `server/src/refract/scheduling/retention.py`: history retention. It prunes old transcript content and
//! job rows once at start and then hourly.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use refract_agent_cli::transport::BoxFuture;
use tokio::task::JoinHandle;

use crate::config::inspection::iso_utc;
use crate::store::{Database, StoreError};

pub const RETENTION_INTERVAL_S: u64 = 3600;
pub const DEFAULT_RETENTION_DAYS: i64 = 7;
pub const JOB_ROWS_RETENTION_DAYS: i64 = 365;

fn iso_days_ago(days: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_micros() as i64);
    let then = now - days * 86_400 * 1_000_000;
    iso_utc(
        then.div_euclid(1_000_000),
        then.rem_euclid(1_000_000) as u32,
    )
}

/// Drop the content of jobs that are older than `days`, and the rows of jobs that are older than a year.
pub async fn prune(database: &Database, days: i64) -> Result<(), StoreError> {
    database
        .prune_retention(&iso_days_ago(days), &iso_days_ago(JOB_ROWS_RETENTION_DAYS))
        .await
        .map(|_| ())
}

/// Prunes the retained history once.
pub type PruneNow = Arc<dyn Fn() -> BoxFuture<'static, Result<(), StoreError>> + Send + Sync>;

/// Runs `prune_now` every `RETENTION_INTERVAL_S` until stopped.
pub struct RetentionSweep {
    prune_now: PruneNow,
    interval: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RetentionSweep {
    pub fn new(prune_now: PruneNow) -> Self {
        Self::with_interval(prune_now, Duration::from_secs(RETENTION_INTERVAL_S))
    }

    pub fn with_interval(prune_now: PruneNow, interval: Duration) -> Self {
        Self {
            prune_now,
            interval,
            task: Mutex::new(None),
        }
    }

    pub fn start(&self) {
        let prune_now = self.prune_now.clone();
        let interval = self.interval;
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                if let Err(error) = prune_now().await {
                    tracing::warn!(
                        event = "history.retention_failed",
                        error = %error,
                        "History retention failed"
                    );
                }
            }
        });
        *self
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(task);
    }

    pub async fn stop(&self) {
        let task = self
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    //! The cases of tests/test_retention.py.

    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;
    use crate::store::testing::{db_with_project, job};

    /// Create a started job with one attempt that holds one step.
    async fn started_job(database: &Database, job_id: &str, step: &str, status: &str) {
        database.create_job(job(job_id)).await.unwrap();
        database.start_job(job_id).await.unwrap();
        let attempt = database
            .begin_attempt(job_id, "primary", "initial", "", None, "")
            .await
            .unwrap()
            .unwrap();
        database
            .update_attempt_steps(attempt, json!([{"title": step, "status": status}]))
            .await
            .unwrap();
    }

    async fn succeed(database: &Database, job_id: &str) {
        let finish = crate::store::jobs::FinishJob {
            target: "primary".to_owned(),
            ..Default::default()
        };
        database
            .finish_job(job_id, "succeeded", finish)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn retention_prunes_content_at_7_days_and_rows_at_365_days() {
        let dir = tempfile::tempdir().unwrap();
        let database = db_with_project(&dir).await;
        for job_id in ["eight-days", "four-hundred-days"] {
            started_job(&database, job_id, "Run step", "done").await;
            succeed(&database, job_id).await;
        }
        let (eight_days, four_hundred_days) = (iso_days_ago(8), iso_days_ago(400));
        database
            .write(move |tx| {
                tx.execute(
                    "UPDATE jobs SET updated_at=?1 WHERE id IN ('eight-days', 'four-hundred-days')",
                    [&eight_days],
                )?;
                tx.execute(
                    "UPDATE jobs SET updated_at=?1 WHERE id='four-hundred-days'",
                    [&four_hundred_days],
                )
            })
            .await
            .unwrap();

        prune(&database, DEFAULT_RETENTION_DAYS).await.unwrap();

        let eight = database.job_record("eight-days").await.unwrap().unwrap();
        assert_eq!(eight["content_pruned"], json!(1));
        assert!(eight["prompt"].is_null());
        assert!(database.job_steps("eight-days").await.unwrap().is_none());
        assert!(
            database
                .job_attempts("eight-days")
                .await
                .unwrap()
                .iter()
                .all(|row| row["steps"].is_null())
        );
        assert!(
            database
                .job_record("four-hundred-days")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn lifecycle_retention_preserves_active_and_recent_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let database = db_with_project(&dir).await;
        for name in ["old", "recent", "active"] {
            started_job(&database, name, &format!("Step for {name}"), "in_progress").await;
            if name != "active" {
                succeed(&database, name).await;
            }
            if name != "recent" {
                let name = name.to_owned();
                database
                    .write(move |tx| {
                        tx.execute(
                            "UPDATE jobs SET updated_at='2000-01-01' WHERE id=?1",
                            [&name],
                        )
                    })
                    .await
                    .unwrap();
            }
            database
                .append_stream(
                    name,
                    vec![json!({"attempt": 1, "kind": "assistant_message", "data": {"text": "hello"}})],
                )
                .await
                .unwrap();
        }

        prune(&database, DEFAULT_RETENTION_DAYS).await.unwrap();

        assert!(database.job("old").await.unwrap().is_none());
        assert!(!database.stream_path("old").exists());
        assert!(database.job("recent").await.unwrap().is_some());
        assert!(database.stream_path("recent").exists());
        let step =
            |name: &str| json!([{"title": format!("Step for {name}"), "status": "in_progress"}]);
        assert_eq!(
            database.job_steps("recent").await.unwrap(),
            Some(step("recent"))
        );
        assert!(database.job("active").await.unwrap().is_some());
        assert!(database.stream_path("active").exists());
        assert_eq!(
            database.job_steps("active").await.unwrap(),
            Some(step("active"))
        );
    }

    #[tokio::test]
    async fn the_periodic_sweep_retries_after_a_failure_and_stops() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let prune_now: PruneNow = Arc::new(move || {
            let call = counter.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                if call == 2 {
                    return Err(StoreError::Closed);
                }
                Ok(())
            })
        });
        let sweep = RetentionSweep::with_interval(prune_now, Duration::from_millis(1));
        assert!(sweep.task.lock().unwrap().is_none());
        sweep.start();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while calls.load(Ordering::SeqCst) < 3 {
            assert!(
                std::time::Instant::now() < deadline,
                "the sweep did not retry after a failure"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let task_finished = {
            let guard = sweep.task.lock().unwrap();
            guard.as_ref().map(JoinHandle::is_finished)
        };
        assert_eq!(task_finished, Some(false));

        sweep.stop().await;

        assert!(sweep.task.lock().unwrap().is_none());
        let stopped_at = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(calls.load(Ordering::SeqCst), stopped_at);
    }
}
