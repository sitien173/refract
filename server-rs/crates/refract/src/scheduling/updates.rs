//! Port of `server/src/refract/scheduling/updates.py`: the periodic update check and the one-time desktop
//! notification for a new Refract release.
//!
//! `UpdateSource` holds the functions that Python imports from `updater` and `notifications`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;

pub const UPDATE_INITIAL_DELAY_S: f64 = 15.0;
pub const UPDATE_POLL_INTERVAL_S: f64 = 3600.0;

/// The update functions of the updater and the notifications. Every method may block.
pub trait UpdateSource: Send + Sync {
    /// Whether the update check is off.
    fn update_check_disabled(&self) -> bool;
    /// Run one check and store its status under `home`.
    fn run_check(&self, home: &Path);
    /// The version that the last check found, when it is newer than this one.
    fn read_update_status(&self, home: &Path) -> Option<String>;
    /// Claim the one notification of `version`. False when it was claimed before.
    fn claim_update_notification(&self, home: &Path, version: &str) -> bool;
    /// Show the desktop notification. False when it could not be shown.
    fn send_update_notification(&self, version: &str) -> bool;
}

/// Checks for a newer Refract release on a timer and sends a one-time desktop notice.
pub struct UpdateNotifier {
    home: PathBuf,
    source: Arc<dyn UpdateSource>,
    notifications_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    initial_delay: Duration,
    interval: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

fn warn_notification_failed(version: &str) {
    tracing::warn!(
        event = "update.desktop_notification_failed",
        version,
        "Update desktop notification failed"
    );
}

impl UpdateNotifier {
    pub fn new(
        home: PathBuf,
        source: Arc<dyn UpdateSource>,
        notifications_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self::with_timing(
            home,
            source,
            notifications_enabled,
            Duration::from_secs_f64(UPDATE_INITIAL_DELAY_S),
            Duration::from_secs_f64(UPDATE_POLL_INTERVAL_S),
        )
    }

    pub fn with_timing(
        home: PathBuf,
        source: Arc<dyn UpdateSource>,
        notifications_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
        initial_delay: Duration,
        interval: Duration,
    ) -> Self {
        Self {
            home,
            source,
            notifications_enabled,
            initial_delay,
            interval,
            task: Mutex::new(None),
        }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<JoinHandle<()>>> {
        self.task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn start(&self) {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let (home, source, enabled) = (
            self.home.clone(),
            self.source.clone(),
            self.notifications_enabled.clone(),
        );
        let (initial_delay, interval) = (self.initial_delay, self.interval);
        *slot = Some(tokio::spawn(async move {
            tokio::time::sleep(initial_delay).await;
            loop {
                let (home, source, enabled) = (home.clone(), source.clone(), enabled.clone());
                let checked =
                    tokio::task::spawn_blocking(move || check_once(&home, &*source, &*enabled))
                        .await;
                if checked.is_err() {
                    tracing::warn!(event = "update.check_failed", "Update check failed");
                }
                tokio::time::sleep(interval).await;
            }
        }));
    }

    pub async fn stop(&self) {
        let task = self.slot().take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// Run one check on the calling thread.
    pub fn check_once(&self) {
        check_once(&self.home, &*self.source, &*self.notifications_enabled);
    }
}

fn check_once(
    home: &Path,
    source: &dyn UpdateSource,
    notifications_enabled: &(dyn Fn() -> bool + Send + Sync),
) {
    if source.update_check_disabled() {
        return;
    }
    source.run_check(home);
    let Some(version) = source.read_update_status(home) else {
        return;
    };
    if !notifications_enabled() {
        return;
    }
    if !source.claim_update_notification(home, &version) {
        return;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        source.send_update_notification(&version)
    })) {
        Ok(true) => {}
        Ok(false) | Err(_) => warn_notification_failed(&version),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    struct Fake {
        disabled: AtomicBool,
        version: Mutex<Option<String>>,
        claim: AtomicBool,
        send_ok: AtomicBool,
        send_panics: AtomicBool,
        checks: AtomicUsize,
        sent: Mutex<Vec<String>>,
    }

    impl UpdateSource for Fake {
        fn update_check_disabled(&self) -> bool {
            self.disabled.load(Ordering::SeqCst)
        }
        fn run_check(&self, _home: &Path) {
            self.checks.fetch_add(1, Ordering::SeqCst);
        }
        fn read_update_status(&self, _home: &Path) -> Option<String> {
            self.version.lock().unwrap().clone()
        }
        fn claim_update_notification(&self, _home: &Path, _version: &str) -> bool {
            self.claim.load(Ordering::SeqCst)
        }
        fn send_update_notification(&self, version: &str) -> bool {
            assert!(!self.send_panics.load(Ordering::SeqCst), "boom");
            self.sent.lock().unwrap().push(version.to_owned());
            self.send_ok.load(Ordering::SeqCst)
        }
    }

    fn fake(version: Option<&str>) -> Arc<Fake> {
        let fake = Arc::new(Fake::default());
        *fake.version.lock().unwrap() = version.map(str::to_owned);
        fake.claim.store(true, Ordering::SeqCst);
        fake.send_ok.store(true, Ordering::SeqCst);
        fake
    }

    fn notifier(fake: &Arc<Fake>, enabled: bool) -> UpdateNotifier {
        UpdateNotifier::with_timing(
            PathBuf::from("home"),
            fake.clone(),
            Arc::new(move || enabled),
            Duration::from_millis(5),
            Duration::from_millis(5),
        )
    }

    #[test]
    fn a_new_version_sends_one_notification() {
        let fake = fake(Some("9.9.9"));
        notifier(&fake, true).check_once();
        assert_eq!(*fake.sent.lock().unwrap(), ["9.9.9"]);
        assert_eq!(fake.checks.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn nothing_is_sent_when_disabled_unclaimed_or_without_a_version() {
        let disabled = fake(Some("9.9.9"));
        disabled.disabled.store(true, Ordering::SeqCst);
        notifier(&disabled, true).check_once();
        assert_eq!(disabled.checks.load(Ordering::SeqCst), 0);
        let quiet = fake(Some("9.9.9"));
        notifier(&quiet, false).check_once();
        assert!(quiet.sent.lock().unwrap().is_empty());
        let unclaimed = fake(Some("9.9.9"));
        unclaimed.claim.store(false, Ordering::SeqCst);
        notifier(&unclaimed, true).check_once();
        assert!(unclaimed.sent.lock().unwrap().is_empty());
        let none = fake(None);
        notifier(&none, true).check_once();
        assert!(none.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_or_panicking_notification_does_not_stop_the_check() {
        let failed = fake(Some("1.2.3"));
        failed.send_ok.store(false, Ordering::SeqCst);
        notifier(&failed, true).check_once();
        assert_eq!(failed.sent.lock().unwrap().len(), 1);
        let panicking = fake(Some("1.2.3"));
        panicking.send_panics.store(true, Ordering::SeqCst);
        notifier(&panicking, true).check_once();
    }

    #[tokio::test]
    async fn the_timer_checks_again_until_stopped() {
        let fake = fake(None);
        let notifier = notifier(&fake, true);
        notifier.start();
        notifier.start();
        tokio::time::timeout(Duration::from_secs(5), async {
            while fake.checks.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        notifier.stop().await;
        let after_stop = fake.checks.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(fake.checks.load(Ordering::SeqCst) <= after_stop + 1);
    }
}
