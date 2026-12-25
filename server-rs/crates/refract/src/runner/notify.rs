//! Port of `server/src/refract/runner/notify.py`: job notifications. The resource notifier runs first. Then a
//! terminal job can send a desktop notification when the configuration enables it.

use std::path::Path;
use std::sync::Arc;

use refract_agent_cli::transport::BoxFuture;

use crate::config::models::NotificationsConfig;
use crate::models::JobView;
use crate::store::Database;

/// Tells the clients of the resource subscriptions that a job changed. It ports `JobNotifier` of Python.
pub trait JobNotifier: Send + Sync {
    fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// Shows a desktop notification for a terminal job. It ports `send_job_notification` and may block.
pub trait DesktopNotifier: Send + Sync {
    /// Return false when the notification could not be shown.
    fn send(&self, job: &JobView, project_name: &str) -> bool;
}

const DESKTOP_NOTIFICATION_FAILED: &str = "Desktop notification failed";

fn warn_desktop(job_id: &str, error: Option<&str>) {
    match error {
        Some(error) => tracing::warn!(
            event = "job.desktop_notification_failed",
            job_id,
            error,
            "{DESKTOP_NOTIFICATION_FAILED}"
        ),
        None => tracing::warn!(
            event = "job.desktop_notification_failed",
            job_id,
            "{DESKTOP_NOTIFICATION_FAILED}"
        ),
    }
}

/// Call the resource notifier, then send a desktop notification for a terminal job when it is enabled.
pub async fn notify_job(
    database: &Database,
    notifications: &NotificationsConfig,
    notifier: &dyn JobNotifier,
    desktop: &Arc<dyn DesktopNotifier>,
    job_id: &str,
) {
    let mut job: Option<JobView> = None;
    let mut lookup_error: Option<String> = None;
    if notifications.enabled {
        match database.job(job_id).await {
            Ok(found) => job = found,
            Err(error) => lookup_error = Some(error.to_string()),
        }
    }
    if let Err(error) = notifier.notify(job_id).await {
        tracing::warn!(
            event = "job.resource_notification_failed",
            job_id,
            error = error.as_str(),
            "Job resource notification failed"
        );
    }
    if !notifications.enabled {
        return;
    }
    if let Some(error) = lookup_error {
        warn_desktop(job_id, Some(&error));
        return;
    }
    let Some(job) = job.filter(|job| job.state.is_terminal()) else {
        return;
    };
    let project = match database.project(&job.project_id).await {
        Ok(Some(project)) => project,
        Ok(None) => return,
        Err(error) => {
            warn_desktop(job_id, Some(&error.to_string()));
            return;
        }
    };
    let name = Path::new(&project.root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let desktop = desktop.clone();
    let sent = tokio::task::spawn_blocking(move || desktop.send(&job, &name)).await;
    match sent {
        Ok(true) => {}
        Ok(false) => warn_desktop(job_id, None),
        Err(error) => warn_desktop(job_id, Some(&error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::models::JobState;
    use crate::store::testing::{add_job, db_with_project, sql};

    #[derive(Default)]
    struct Resource {
        calls: Mutex<Vec<String>>,
        fail: bool,
    }

    impl JobNotifier for Resource {
        fn notify<'a>(&'a self, job_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            self.calls.lock().unwrap().push(job_id.to_string());
            let fail = self.fail;
            Box::pin(async move {
                if fail {
                    Err("boom".to_string())
                } else {
                    Ok(())
                }
            })
        }
    }

    struct Desktop {
        sent: Mutex<Vec<(String, JobState, String)>>,
        succeed: bool,
    }

    impl Desktop {
        fn new(succeed: bool) -> Arc<Self> {
            Arc::new(Self {
                sent: Mutex::new(Vec::new()),
                succeed,
            })
        }
    }

    impl DesktopNotifier for Desktop {
        fn send(&self, job: &JobView, project_name: &str) -> bool {
            self.sent
                .lock()
                .unwrap()
                .push((job.id.clone(), job.state, project_name.to_string()));
            self.succeed
        }
    }

    async fn database(dir: &tempfile::TempDir, state: &'static str) -> Database {
        let db = db_with_project(dir).await;
        add_job(&db, "j1").await;
        match state {
            "succeeded" => sql(&db, "UPDATE jobs SET state='succeeded' WHERE id='j1'").await,
            "failed" => sql(&db, "UPDATE jobs SET state='failed' WHERE id='j1'").await,
            _ => {}
        }
        db
    }

    async fn run(db: &Database, enabled: bool, resource: &Resource, desktop: &Arc<Desktop>) {
        let as_dyn: Arc<dyn DesktopNotifier> = desktop.clone();
        notify_job(
            db,
            &NotificationsConfig { enabled },
            resource,
            &as_dyn,
            "j1",
        )
        .await;
    }

    #[tokio::test]
    async fn a_disabled_configuration_calls_only_the_resource_notifier() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(&dir, "succeeded").await;
        let (resource, desktop) = (Resource::default(), Desktop::new(true));

        run(&db, false, &resource, &desktop).await;

        assert_eq!(*resource.calls.lock().unwrap(), ["j1"]);
        assert!(desktop.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_terminal_job_sends_a_desktop_notification_named_after_the_project_folder() {
        for state in ["succeeded", "failed"] {
            let dir = tempfile::tempdir().unwrap();
            let db = database(&dir, state).await;
            let (resource, desktop) = (Resource::default(), Desktop::new(true));

            run(&db, true, &resource, &desktop).await;

            let expected = if state == "succeeded" {
                JobState::Succeeded
            } else {
                JobState::Failed
            };
            assert_eq!(
                *desktop.sent.lock().unwrap(),
                [("j1".to_string(), expected, "p".to_string())]
            );
        }
    }

    #[tokio::test]
    async fn a_job_that_is_not_terminal_sends_no_desktop_notification() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(&dir, "queued").await;
        let (resource, desktop) = (Resource::default(), Desktop::new(true));

        run(&db, true, &resource, &desktop).await;

        assert_eq!(*resource.calls.lock().unwrap(), ["j1"]);
        assert!(desktop.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failing_resource_notifier_does_not_stop_the_desktop_notification() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(&dir, "succeeded").await;
        let (resource, desktop) = (
            Resource {
                fail: true,
                ..Resource::default()
            },
            Desktop::new(true),
        );

        run(&db, true, &resource, &desktop).await;

        assert_eq!(desktop.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_desktop_notifier_that_reports_failure_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = database(&dir, "succeeded").await;
        let (resource, desktop) = (Resource::default(), Desktop::new(false));

        run(&db, true, &resource, &desktop).await;

        assert_eq!(desktop.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_job_sends_no_desktop_notification() {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        let (resource, desktop) = (Resource::default(), Desktop::new(true));

        run(&db, true, &resource, &desktop).await;

        assert_eq!(*resource.calls.lock().unwrap(), ["j1"]);
        assert!(desktop.sent.lock().unwrap().is_empty());
    }
}
