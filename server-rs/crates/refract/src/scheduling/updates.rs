//! The periodic update check and the one-time desktop
//! notification for a new Refract release.
//!
//! `UpdateSource` holds the functions that Python imports from `updater` and `notifications`.

use std::any::Any;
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
    pub(crate) home: PathBuf,
    source: Arc<dyn UpdateSource>,
    pub(crate) notifications_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub(crate) initial_delay: Duration,
    pub(crate) interval: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

fn warn_notification_failed(version: &str, error: &str) {
    tracing::warn!(
        event = "update.desktop_notification_failed",
        version,
        error,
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
                // A thread of its own: the tokio runtime waits for its blocking tasks when it shuts down, and a
                // slow check must not delay the daemon exit.
                let (done, checked) = tokio::sync::oneshot::channel();
                let spawned = std::thread::Builder::new()
                    .name("refract-update-check".to_owned())
                    .spawn(move || {
                        let check = || check_once(&home, &*source, &*enabled);
                        let result = catch_unwind(AssertUnwindSafe(check));
                        let _ = done.send(result.map_err(|panic| panic_text(&*panic)));
                    });
                let error = match spawned {
                    Ok(_) => checked.await.ok().and_then(Result::err),
                    Err(error) => Some(error.to_string()),
                };
                if let Some(error) = error {
                    tracing::warn!(event = "update.check_failed", error, "Update check failed");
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

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.slot().as_ref().is_some_and(|task| !task.is_finished())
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
        Ok(false) => warn_notification_failed(&version, ""),
        Err(panic) => warn_notification_failed(&version, &panic_text(&*panic)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread::ThreadId;
    use std::time::Instant;

    use super::*;
    use crate::runner::test_support::{capture_logs, events_named};

    #[derive(Default)]
    struct Fake {
        disabled: AtomicBool,
        version: Mutex<Option<String>>,
        claim: AtomicBool,
        send_ok: AtomicBool,
        send_panics: AtomicBool,
        checks: AtomicUsize,
        sent: Mutex<Vec<String>>,
        /// Each claimed version, when `claim_once` is set.
        claimed: Mutex<Vec<String>>,
        claim_once: AtomicBool,
        check_panics_once: AtomicBool,
        check_threads: Mutex<Vec<ThreadId>>,
    }

    impl UpdateSource for Fake {
        fn update_check_disabled(&self) -> bool {
            self.disabled.load(Ordering::SeqCst)
        }
        fn run_check(&self, _home: &Path) {
            self.checks.fetch_add(1, Ordering::SeqCst);
            self.check_threads
                .lock()
                .unwrap()
                .push(std::thread::current().id());
            assert!(
                !self.check_panics_once.swap(false, Ordering::SeqCst),
                "transient check failure"
            );
        }
        fn read_update_status(&self, _home: &Path) -> Option<String> {
            self.version.lock().unwrap().clone()
        }
        fn claim_update_notification(&self, _home: &Path, version: &str) -> bool {
            if !self.claim.load(Ordering::SeqCst) {
                return false;
            }
            let mut claimed = self.claimed.lock().unwrap();
            if self.claim_once.load(Ordering::SeqCst) && claimed.iter().any(|old| old == version) {
                return false;
            }
            claimed.push(version.to_owned());
            true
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

    async fn until(done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn the_default_timing_is_fifteen_seconds_then_hourly() {
        let notifier = UpdateNotifier::new(PathBuf::from("home"), fake(None), Arc::new(|| true));
        assert_eq!(notifier.initial_delay, Duration::from_secs(15));
        assert_eq!(notifier.interval, Duration::from_secs(3600));
    }

    #[tokio::test]
    async fn the_timer_sends_one_notification_per_version_off_the_runtime_thread() {
        let fake = fake(Some("2.6.0"));
        fake.claim_once.store(true, Ordering::SeqCst);
        let notifier = notifier(&fake, true);
        let checks = || fake.checks.load(Ordering::SeqCst);
        notifier.start();
        until(|| checks() >= 4).await;
        assert_eq!(*fake.sent.lock().unwrap(), ["2.6.0"]);
        *fake.version.lock().unwrap() = Some("2.7.0".to_owned());
        let seen = checks();
        until(|| checks() >= seen + 3).await;
        notifier.stop().await;
        assert_eq!(*fake.sent.lock().unwrap(), ["2.6.0", "2.7.0"]);
        let this = std::thread::current().id();
        assert!(
            fake.check_threads
                .lock()
                .unwrap()
                .iter()
                .all(|id| *id != this)
        );
    }

    #[tokio::test]
    async fn no_claim_is_taken_while_notifications_are_off() {
        let fake = fake(Some("2.6.0"));
        fake.claim_once.store(true, Ordering::SeqCst);
        let on = Arc::new(AtomicBool::new(false));
        let enabled = on.clone();
        let notifier = UpdateNotifier::with_timing(
            PathBuf::from("home"),
            fake.clone(),
            Arc::new(move || enabled.load(Ordering::SeqCst)),
            Duration::ZERO,
            Duration::from_millis(5),
        );
        notifier.start();
        until(|| fake.checks.load(Ordering::SeqCst) >= 2).await;
        assert!(fake.claimed.lock().unwrap().is_empty());
        assert!(fake.sent.lock().unwrap().is_empty());
        on.store(true, Ordering::SeqCst);
        until(|| !fake.sent.lock().unwrap().is_empty()).await;
        notifier.stop().await;
        assert_eq!(*fake.sent.lock().unwrap(), ["2.6.0"]);
        assert_eq!(*fake.claimed.lock().unwrap(), ["2.6.0"]);
    }

    #[tokio::test]
    async fn a_panicking_check_is_logged_and_the_next_one_still_notifies() {
        let (_guard, events) = capture_logs();
        let fake = fake(Some("2.6.0"));
        fake.check_panics_once.store(true, Ordering::SeqCst);
        let notifier = notifier(&fake, true);
        notifier.start();
        until(|| !fake.sent.lock().unwrap().is_empty()).await;
        notifier.stop().await;
        let warnings = events_named(&events, "update.check_failed");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].level, tracing::Level::WARN);
        assert_eq!(warnings[0].field("error"), "transient check failure");
    }

    #[test]
    fn a_failed_notification_is_logged_and_keeps_its_claim() {
        let (_guard, events) = capture_logs();
        let fake = fake(Some("2.6.0"));
        fake.claim_once.store(true, Ordering::SeqCst);
        let notifier = notifier(&fake, true);
        fake.send_panics.store(true, Ordering::SeqCst);
        notifier.check_once();
        notifier.check_once();
        fake.send_panics.store(false, Ordering::SeqCst);
        fake.send_ok.store(false, Ordering::SeqCst);
        *fake.version.lock().unwrap() = Some("2.7.0".to_owned());
        notifier.check_once();
        notifier.check_once();
        assert_eq!(*fake.claimed.lock().unwrap(), ["2.6.0", "2.7.0"]);
        assert_eq!(*fake.sent.lock().unwrap(), ["2.7.0"]);
        let warnings = events_named(&events, "update.desktop_notification_failed");
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().all(|w| w.level == tracing::Level::WARN));
        assert_eq!(warnings[0].field("error"), "boom");
    }

    #[tokio::test]
    async fn nothing_runs_before_the_initial_delay_and_a_second_start_keeps_the_task() {
        let fake = fake(None);
        let notifier = UpdateNotifier::new(PathBuf::from("home"), fake.clone(), Arc::new(|| true));
        notifier.stop().await;
        notifier.start();
        let first = notifier.slot().as_ref().map(JoinHandle::id);
        notifier.start();
        assert_eq!(notifier.slot().as_ref().map(JoinHandle::id), first);
        tokio::time::sleep(Duration::from_millis(20)).await;
        notifier.stop().await;
        assert!(notifier.slot().is_none());
        assert_eq!(fake.checks.load(Ordering::SeqCst), 0);
    }

    /// A source whose check blocks until the test drops the sender. It records the name of the check thread.
    struct Blocking {
        entered: Mutex<mpsc::Sender<Option<String>>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl UpdateSource for Blocking {
        fn update_check_disabled(&self) -> bool {
            false
        }
        fn run_check(&self, _home: &Path) {
            let name = std::thread::current().name().map(str::to_owned);
            self.entered.lock().unwrap().send(name).unwrap();
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(4));
        }
        fn read_update_status(&self, _home: &Path) -> Option<String> {
            None
        }
        fn claim_update_notification(&self, _home: &Path, _version: &str) -> bool {
            false
        }
        fn send_update_notification(&self, _version: &str) -> bool {
            false
        }
    }

    #[test]
    fn a_blocked_check_delays_neither_stop_nor_the_runtime_shutdown() {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let source = Arc::new(Blocking {
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let started = Instant::now();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let name = runtime.block_on(async {
            let notifier = UpdateNotifier::with_timing(
                PathBuf::from("home"),
                source,
                Arc::new(|| true),
                Duration::ZERO,
                Duration::from_secs(60),
            );
            notifier.start();
            let name = loop {
                if let Ok(name) = entered.try_recv() {
                    break name;
                }
                assert!(started.elapsed() < Duration::from_secs(5), "no check");
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            let stopping = Instant::now();
            notifier.stop().await;
            assert!(stopping.elapsed() < Duration::from_secs(1));
            name
        });
        drop(runtime);
        let elapsed = started.elapsed();
        drop(release);
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_eq!(name.as_deref(), Some("refract-update-check"));
    }
}
