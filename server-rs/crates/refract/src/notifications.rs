//! Desktop notifications for terminal jobs, session asks, and updates.

use crate::models::JobView;
use crate::runner::notify::DesktopNotifier;
use crate::runtime::SessionAskNotifier;

const APPLICATION: &str = "Refract";

/// The title and the message of one notification.
type Text = (String, String);

/// False when `REFRACT_DESKTOP_NOTIFICATIONS=0`, otherwise true.
fn enabled(value: Option<String>) -> bool {
    value.is_none_or(|value| value.trim() != "0")
}

fn job_text(job: &JobView, project_name: &str) -> Text {
    let target = if job.target_id.is_empty() {
        "-"
    } else {
        &job.target_id
    };
    (
        format!("Refract job {}", job.state.as_str()),
        format!(
            "{project_name} / {} / {} / {target}",
            job.session, job.agent
        ),
    )
}

fn update_text(version: &str) -> Text {
    (
        "Refract update available".to_owned(),
        format!("Refract {version} is available. Run: refract update"),
    )
}

fn session_ask_text(kind: &str, project_name: &str) -> Text {
    let title = if kind == "question" {
        "Refract question"
    } else {
        "Refract session waiting"
    };
    (title.to_owned(), project_name.to_owned())
}

fn notification((title, message): Text) -> notify_rust::Notification {
    let mut notification = notify_rust::Notification::new();
    notification
        .appname(APPLICATION)
        .summary(&title)
        .body(&message);
    // `notifypy` shows its toast under the same application ID.
    #[cfg(windows)]
    notification.app_id(APPLICATION);
    notification
}

/// Show a notification. It returns false when the desktop refuses it.
fn show(text: Text) -> bool {
    if !enabled(switch()) {
        return true;
    }
    deliver(notification(text))
}

#[cfg(not(test))]
fn switch() -> Option<String> {
    std::env::var("REFRACT_DESKTOP_NOTIFICATIONS").ok()
}

#[cfg(not(test))]
fn deliver(notification: notify_rust::Notification) -> bool {
    notification.show().is_ok()
}

// A unit test never reaches the desktop, and it sets the switch without a change to the process environment.
#[cfg(test)]
use tests::{deliver, switch};

/// Send a desktop notification when a job completes.
pub fn send_job_notification(job: &JobView, project_name: &str) -> bool {
    show(job_text(job, project_name))
}

/// Send a desktop notification when a newer Refract release is available.
pub fn send_update_notification(version: &str) -> bool {
    show(update_text(version))
}

/// Send a desktop notification for a session ask. The message holds the project folder, never the text.
pub fn send_session_ask_notification(kind: &str, project_name: &str) -> bool {
    show(session_ask_text(kind, project_name))
}

/// The notifier of the daemon.
pub struct Desktop;

impl DesktopNotifier for Desktop {
    fn send(&self, job: &JobView, project_name: &str) -> bool {
        send_job_notification(job, project_name)
    }
}

impl SessionAskNotifier for Desktop {
    fn send(&self, kind: &str, project_name: &str) -> bool {
        send_session_ask_notification(kind, project_name)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::store::testing::{add_job, db_with_project, sql};

    thread_local! {
        static SWITCH: RefCell<Option<String>> = const { RefCell::new(None) };
        static DELIVERED: RefCell<Vec<notify_rust::Notification>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn switch() -> Option<String> {
        SWITCH.with_borrow(Clone::clone)
    }

    pub(super) fn deliver(notification: notify_rust::Notification) -> bool {
        DELIVERED.with_borrow_mut(|sent| sent.push(notification));
        true
    }

    async fn job(change: &'static str) -> JobView {
        let dir = tempfile::tempdir().unwrap();
        let db = db_with_project(&dir).await;
        add_job(&db, "j1").await;
        sql(&db, change).await;
        db.job("j1").await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_job_notification_names_the_state_and_the_route() {
        let mut job = job("UPDATE jobs SET state='succeeded' WHERE id='j1'").await;
        job.session = "auth".into();
        job.agent = "worker".into();
        job.target_id = "codex-1".into();
        assert_eq!(
            job_text(&job, "web-app"),
            (
                "Refract job succeeded".into(),
                "web-app / auth / worker / codex-1".into()
            )
        );
        job.target_id = String::new();
        assert_eq!(job_text(&job, "cli-tool").1, "cli-tool / auth / worker / -");
    }

    #[tokio::test]
    async fn a_job_notification_omits_the_result() {
        let mut job = job("UPDATE jobs SET state='failed' WHERE id='j1'").await;
        job.result.text = "SECRET_PASSWORD_12345".into();
        job.result.error = "FAILED_AUTHENTICATION_TOKEN_XYZ".into();
        let (title, message) = job_text(&job, "infra");
        assert_eq!(title, "Refract job failed");
        for secret in ["SECRET", "TOKEN"] {
            assert!(!format!("{title}{message}").contains(secret));
        }
    }

    #[test]
    fn an_update_notification_names_the_version_and_the_command() {
        assert_eq!(
            update_text("4.2.0"),
            (
                "Refract update available".into(),
                "Refract 4.2.0 is available. Run: refract update".into()
            )
        );
    }

    #[test]
    fn a_session_ask_notification_holds_only_the_project() {
        for (kind, title) in [
            ("question", "Refract question"),
            ("reply", "Refract session waiting"),
        ] {
            assert_eq!(
                session_ask_text(kind, "web-app"),
                (title.into(), "web-app".into())
            );
        }
    }

    #[test]
    fn the_switch_turns_the_desktop_off_only_for_zero() {
        assert!(enabled(None));
        assert!(enabled(Some("1".into())));
        assert!(enabled(Some(String::new())));
        assert!(!enabled(Some(" 0 ".into())));
    }

    #[tokio::test]
    async fn the_switch_turns_every_notification_off() {
        let job = job("UPDATE jobs SET state='succeeded' WHERE id='j1'").await;
        for (value, sent) in [("0", 0), (" 0 ", 0), ("1", 3), ("", 3)] {
            SWITCH.set(Some(value.to_owned()));
            DELIVERED.take();
            assert!(send_job_notification(&job, "alpha"), "{value:?}");
            assert!(send_update_notification("9.9.9"), "{value:?}");
            assert!(
                send_session_ask_notification("question", "alpha"),
                "{value:?}"
            );
            assert_eq!(DELIVERED.take().len(), sent, "{value:?}");
        }
        SWITCH.set(None);
    }

    #[test]
    fn a_notification_is_shown_under_the_application_name() {
        let shown = notification(update_text("4.2.0"));
        assert_eq!(shown.appname, "Refract");
        assert_eq!(shown.summary, "Refract update available");
        assert_eq!(
            shown.body,
            "Refract 4.2.0 is available. Run: refract update"
        );
    }
}
