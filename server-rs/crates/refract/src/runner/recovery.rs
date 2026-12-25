//! Port of `server/src/refract/runner/recovery.py`: startup recovery. It interrupts jobs that a previous daemon left
//! running and kills their stale worker groups.

use std::sync::Arc;

use serde_json::Value;

use crate::runner::notify::JobNotifier;
use crate::runner::processes::kill_stale_group;
use crate::store::{Database, StoreError};

/// Publishes the events of jobs. It ports the one `Hub.publish` call of recovery.
pub trait TerminalHub: Send + Sync {
    fn publish(&self, job_id: &str, kind: &str);
}

/// Rebuilds the workspace state at startup. It ports `WorkspaceManager.recover`.
pub trait WorkspaceRecovery: Send + Sync {
    /// Delete each unfinished workspace build, set it `failed`, and retry each blocked removal. It may block.
    fn recover(&self);
}

/// Mark `running` jobs `interrupted`, kill their worker groups, notify, and publish `terminal`.
///
/// Return the number of interrupted jobs. `queued` jobs are left for the caller to resume.
pub async fn recover_interrupted(
    database: &Database,
    hub: &dyn TerminalHub,
    notifier: &dyn JobNotifier,
) -> Result<usize, StoreError> {
    database.reset_orphaned_target_probes(None).await?;
    let interrupted = database.interrupt_active_jobs().await?;
    for job in &interrupted {
        let job_id = job
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let pgid = job.get("pgid").and_then(Value::as_i64).unwrap_or(0);
        if pgid != 0 {
            let id = job_id.clone();
            let killed = tokio::task::spawn_blocking(move || kill_stale_group(pgid as u32, &id))
                .await
                .unwrap_or(false);
            tracing::info!(
                event = "job.worker_group",
                job_id = job_id.as_str(),
                pgid,
                killed,
                "Stale worker group checked"
            );
        }
    }
    for job in &interrupted {
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
        if let Err(error) = notifier.notify(job_id).await {
            tracing::warn!(
                job_id,
                error = error.as_str(),
                "Job resource notification failed"
            );
        }
        hub.publish(job_id, "terminal");
    }
    Ok(interrupted.len())
}

/// Delete each unfinished workspace build, set it `failed`, and retry each blocked removal.
pub async fn recover_workspaces(workspaces: Arc<dyn WorkspaceRecovery>) {
    let _ = tokio::task::spawn_blocking(move || workspaces.recover()).await;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use refract_agent_cli::transport::BoxFuture;

    use super::*;
    use crate::runner::attempts::harness::*;
    use crate::runner::drivers::{DriverOutcome, DriverResult};
    use crate::store::jobs::NewJob;

    #[derive(Default)]
    struct RecordingHub {
        published: Mutex<Vec<(String, String)>>,
    }

    impl TerminalHub for RecordingHub {
        fn publish(&self, job_id: &str, kind: &str) {
            self.published
                .lock()
                .unwrap()
                .push((job_id.to_owned(), kind.to_owned()));
        }
    }

    /// Records each notified job. A job in `fail` makes the notifier fail.
    #[derive(Default)]
    struct RecordingNotifier {
        notified: Mutex<Vec<String>>,
        fail: Vec<String>,
    }

    impl JobNotifier for RecordingNotifier {
        fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.notified.lock().unwrap().push(job_id.to_owned());
                if self.fail.iter().any(|failing| failing == job_id) {
                    Err("notification failed".to_owned())
                } else {
                    Ok(())
                }
            })
        }
    }

    async fn database() -> (Fixture, Arc<Database>) {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let database = fixture.database().clone();
        (fixture, database)
    }

    async fn add_job(fixture: &Fixture, job_id: &str, state: &str, pgid: i64) {
        fixture
            .database()
            .create_job(NewJob {
                job_id: job_id.to_owned(),
                project_id: fixture.project.id.clone(),
                agent: "advise".to_owned(),
                profile: "balanced".to_owned(),
                prompt: "p".to_owned(),
                plan_json: "{}".to_owned(),
                session: "s".to_owned(),
                ..NewJob::default()
            })
            .await
            .unwrap();
        let (job_id, state) = (job_id.to_owned(), state.to_owned());
        fixture
            .database()
            .write(move |tx| {
                tx.execute(
                    "UPDATE jobs SET state=?, pgid=? WHERE id=?",
                    rusqlite::params![state, pgid, job_id],
                )
            })
            .await
            .unwrap();
    }

    async fn state_of(database: &Database, job_id: &str) -> String {
        database.job_record(job_id).await.unwrap().unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn recovery_interrupts_running_jobs_leaves_queued_ones_and_publishes_terminal_for_each() {
        let (fixture, database) = database().await;
        add_job(&fixture, "running-1", "running", 0).await;
        add_job(&fixture, "running-2", "running", 0).await;
        add_job(&fixture, "queued-1", "queued", 0).await;
        let (hub, notifier) = (RecordingHub::default(), RecordingNotifier::default());

        let count = recover_interrupted(&database, &hub, &notifier)
            .await
            .unwrap();

        assert_eq!(count, 2);
        assert_eq!(state_of(&database, "running-1").await, "interrupted");
        assert_eq!(state_of(&database, "running-2").await, "interrupted");
        assert_eq!(state_of(&database, "queued-1").await, "queued");
        let mut published = hub.published.lock().unwrap().clone();
        published.sort();
        assert_eq!(
            published,
            [
                ("running-1".to_owned(), "terminal".to_owned()),
                ("running-2".to_owned(), "terminal".to_owned()),
            ]
        );
        let mut notified = notifier.notified.lock().unwrap().clone();
        notified.sort();
        assert_eq!(notified, ["running-1", "running-2"]);
    }

    #[tokio::test]
    async fn recovery_with_no_running_job_does_nothing() {
        let (fixture, database) = database().await;
        add_job(&fixture, "queued-1", "queued", 0).await;
        let (hub, notifier) = (RecordingHub::default(), RecordingNotifier::default());

        let count = recover_interrupted(&database, &hub, &notifier)
            .await
            .unwrap();

        assert_eq!(count, 0);
        assert!(hub.published.lock().unwrap().is_empty());
        assert!(notifier.notified.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failing_notification_does_not_stop_the_publication_of_the_other_jobs() {
        let (fixture, database) = database().await;
        add_job(&fixture, "running-1", "running", 0).await;
        add_job(&fixture, "running-2", "running", 0).await;
        let hub = RecordingHub::default();
        let notifier = RecordingNotifier {
            fail: vec!["running-1".to_owned(), "running-2".to_owned()],
            ..RecordingNotifier::default()
        };

        let count = recover_interrupted(&database, &hub, &notifier)
            .await
            .unwrap();

        assert_eq!(count, 2);
        assert_eq!(hub.published.lock().unwrap().len(), 2);
        assert_eq!(notifier.notified.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn recovery_clears_the_probe_of_a_job_that_no_longer_runs() {
        let (fixture, database) = database().await;
        add_job(&fixture, "running-1", "running", 0).await;
        database
            .write(|tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES ('t:1', 1, '2000-01-01T00:00:00+00:00', 60, 'running-1')",
                    [],
                )
            })
            .await
            .unwrap();
        let (hub, notifier) = (RecordingHub::default(), RecordingNotifier::default());

        recover_interrupted(&database, &hub, &notifier)
            .await
            .unwrap();

        assert_eq!(
            database.target_health("t:1").await.unwrap().probe_job_id,
            ""
        );
    }

    #[tokio::test]
    async fn a_worker_run_records_its_process_group_and_runs_with_the_job_id() {
        // test_worker_groups.py: the worker gets REFRACT_JOB_ID and the job row keeps the process group.
        let respond: Respond = Arc::new(|request| {
            let job_id = request
                .env
                .get("REFRACT_JOB_ID")
                .cloned()
                .unwrap_or_default();
            DriverResult::new(DriverOutcome::Success, "session", job_id, "", "")
        });
        let step = Step {
            respond: Some(respond),
            spawn_pid: Some(4242),
            ..Step::new(ok())
        };
        let fixture = Fixture::new(ScriptedDrivers::new(vec![step]), vec![target("a")]).await;

        let ran = fixture.run(fixture.session_request("s")).await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.job.result.text, ran.job_id);
        let record = fixture
            .database()
            .job_record(&ran.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record["pgid"], 4242);
    }

    #[cfg(target_os = "linux")]
    mod worker_groups {
        use std::collections::HashMap;
        use std::ffi::OsString;
        use std::time::Duration;

        use super::*;
        use crate::runner::processes::spawn_worker;
        use crate::runner::test_support::{process_alive, python, wait_until};

        async fn spawn_group(
            dir: &std::path::Path,
            marker: Option<&str>,
        ) -> crate::runner::processes::WorkerProcess {
            let env: HashMap<String, String> = marker
                .map(|job_id| ("REFRACT_JOB_ID".to_owned(), job_id.to_owned()))
                .into_iter()
                .collect();
            spawn_worker(
                &[
                    OsString::from(python().unwrap()),
                    OsString::from("-c"),
                    OsString::from("import time; time.sleep(60)"),
                ],
                dir,
                &env,
            )
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn a_restart_kills_the_worker_group_of_an_interrupted_job() {
            require_python!();
            let (fixture, database) = database().await;
            let mut worker = spawn_group(fixture.dir.path(), Some("running-1")).await;
            add_job(&fixture, "running-1", "running", i64::from(worker.id())).await;
            let (hub, notifier) = (RecordingHub::default(), RecordingNotifier::default());

            recover_interrupted(&database, &hub, &notifier)
                .await
                .unwrap();

            assert_eq!(state_of(&database, "running-1").await, "interrupted");
            let status = worker.wait().await.unwrap();
            assert!(!status.success());
            assert!(wait_until(Duration::from_secs(5), || !process_alive(
                worker.id()
            )));
        }

        #[tokio::test]
        async fn a_restart_leaves_a_group_without_the_matching_job_id() {
            require_python!();
            for marker in [None, Some("other-job")] {
                let (fixture, database) = database().await;
                let mut worker = spawn_group(fixture.dir.path(), marker).await;
                add_job(&fixture, "running-1", "running", i64::from(worker.id())).await;
                let (hub, notifier) = (RecordingHub::default(), RecordingNotifier::default());

                recover_interrupted(&database, &hub, &notifier)
                    .await
                    .unwrap();

                assert_eq!(state_of(&database, "running-1").await, "interrupted");
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert!(worker.try_wait().unwrap().is_none());
                assert!(process_alive(worker.id()));
                worker.kill().await.unwrap();
            }
        }
    }
}
