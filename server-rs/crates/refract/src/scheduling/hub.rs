//! Port of `server/src/refract/scheduling/hub.py`: in-process wake signals. The database stays the source of truth.
//!
//! A signal carries only `(job_id, kind)`. Subscribers read the database again on every wake-up, so signals can
//! coalesce and a subscriber never trusts a signal as state. A subscription is removed when it is dropped, so it
//! is removed on return, on timeout, and when its task is cancelled.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::watch;

use crate::runner::recovery::TerminalHub;

/// The kinds of signals that the hub accepts.
pub const KINDS: [&str; 9] = [
    "queued",
    "running",
    "terminal",
    "question",
    "answer",
    "steps",
    "progress",
    "session_question",
    "board",
];

/// The signals that a subscription keeps. The oldest signal is evicted past this number.
pub const BACKLOG: usize = 1024;

/// A signal: the job ID and the kind.
pub type Signal = (String, String);

/// The error of a publish with a kind that the hub does not know. It ports the `ValueError` of Python.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKind(pub String);

impl fmt::Display for UnknownKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Unknown hub signal kind: {:?}", self.0)
    }
}

impl std::error::Error for UnknownKind {}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct Backlog {
    signals: VecDeque<Signal>,
    overflowed: bool,
}

struct Shared {
    job_ids: Option<HashSet<String>>,
    wake: watch::Sender<bool>,
    backlog: Mutex<Backlog>,
}

impl Shared {
    fn accepts(&self, job_id: &str) -> bool {
        self.job_ids.as_ref().is_none_or(|ids| ids.contains(job_id))
    }

    fn deliver(&self, signal: Signal) {
        {
            let mut backlog = locked(&self.backlog);
            if backlog.signals.len() == BACKLOG {
                backlog.overflowed = true;
                backlog.signals.pop_front();
            }
            backlog.signals.push_back(signal);
        }
        self.wake.send_replace(true);
    }
}

/// One subscriber. Drop it to remove it from the hub.
pub struct Subscription {
    hub: Arc<Hub>,
    shared: Arc<Shared>,
}

impl Subscription {
    /// Remove the subscription from the hub. It is safe to call more than once.
    pub fn close(&self) {
        self.hub.remove(&self.shared);
    }

    /// Forget earlier wake-ups. Call it before each database read, so a later signal is never missed.
    pub fn clear(&self) {
        self.shared.wake.send_replace(false);
    }

    /// Take the signals that the subscription holds.
    pub fn drain(&self) -> Vec<Signal> {
        locked(&self.shared.backlog).signals.drain(..).collect()
    }

    /// True once if the backlog evicted signals since the last call. The caller must then read the state again.
    pub fn take_overflow(&self) -> bool {
        std::mem::take(&mut locked(&self.shared.backlog).overflowed)
    }

    /// True when a signal or a wake-up arrived since the last `clear`. False on timeout. `None` waits without a limit.
    pub async fn wait(&self, timeout: Option<Duration>) -> bool {
        let mut receiver = self.shared.wake.subscribe();
        let woken = async { receiver.wait_for(|woken| *woken).await.map(|_| ()).is_ok() };
        match timeout {
            None => woken.await,
            Some(limit) => tokio::time::timeout(limit, woken).await.unwrap_or(false),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.close();
    }
}

/// The wake signals of the runtime.
#[derive(Default)]
pub struct Hub {
    subscribers: Mutex<Vec<Arc<Shared>>>,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn subscriber_count(&self) -> usize {
        locked(&self.subscribers).len()
    }

    /// Subscribe to the listed jobs.
    pub fn subscribe<I, S>(self: &Arc<Self>, job_ids: I) -> Subscription
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.attach(Some(job_ids.into_iter().map(Into::into).collect()))
    }

    /// Subscribe to every job.
    pub fn subscribe_all(self: &Arc<Self>) -> Subscription {
        self.attach(None)
    }

    fn attach(self: &Arc<Self>, job_ids: Option<HashSet<String>>) -> Subscription {
        let shared = Arc::new(Shared {
            job_ids,
            wake: watch::channel(false).0,
            backlog: Mutex::new(Backlog::default()),
        });
        locked(&self.subscribers).push(shared.clone());
        Subscription {
            hub: self.clone(),
            shared,
        }
    }

    /// Wake the matching subscribers. It is safe from any thread. An unknown kind is an error.
    pub fn try_publish(&self, job_id: &str, kind: &str) -> Result<(), UnknownKind> {
        if !KINDS.contains(&kind) {
            return Err(UnknownKind(kind.to_owned()));
        }
        let targets: Vec<Arc<Shared>> = locked(&self.subscribers)
            .iter()
            .filter(|subscriber| subscriber.accepts(job_id))
            .cloned()
            .collect();
        for subscriber in targets {
            subscriber.deliver((job_id.to_owned(), kind.to_owned()));
        }
        Ok(())
    }

    /// The same as `try_publish`. A kind that the hub does not know is logged and dropped.
    pub fn publish(&self, job_id: &str, kind: &str) {
        if let Err(error) = self.try_publish(job_id, kind) {
            tracing::error!(job_id, error = %error, "Hub signal dropped");
        }
    }

    /// Wake the subscribers of `job_id`, or all of them, with no signal, so that they check local state.
    pub fn wake(&self, job_id: Option<&str>) {
        let targets: Vec<Arc<Shared>> = locked(&self.subscribers)
            .iter()
            .filter(|subscriber| job_id.is_none_or(|id| subscriber.accepts(id)))
            .cloned()
            .collect();
        for subscriber in targets {
            subscriber.wake.send_replace(true);
        }
    }

    fn remove(&self, shared: &Arc<Shared>) {
        locked(&self.subscribers).retain(|subscriber| !Arc::ptr_eq(subscriber, shared));
    }
}

impl TerminalHub for Hub {
    fn publish(&self, job_id: &str, kind: &str) {
        Hub::publish(self, job_id, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn waits(subscription: &Subscription, millis: u64) -> bool {
        subscription.wait(Some(Duration::from_millis(millis))).await
    }

    #[tokio::test]
    async fn publish_wakes_the_matching_subscriber_with_the_signal() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        hub.publish("b", "queued");
        assert!(!waits(&subscription, 10).await);
        hub.publish("a", "terminal");
        assert!(waits(&subscription, 1000).await);
        assert_eq!(
            subscription.drain(),
            [("a".to_owned(), "terminal".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_signal_published_before_the_wait_is_not_lost() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        hub.publish("a", "question");
        assert!(waits(&subscription, 1000).await);
    }

    #[tokio::test]
    async fn a_subscriber_without_a_filter_sees_every_job() {
        let hub = Hub::new();
        let subscription = hub.subscribe_all();
        hub.publish("a", "queued");
        hub.publish("b", "answer");
        assert!(waits(&subscription, 1000).await);
        assert_eq!(
            subscription.drain(),
            [
                ("a".to_owned(), "queued".to_owned()),
                ("b".to_owned(), "answer".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn an_unknown_kind_is_rejected() {
        let hub = Hub::new();
        assert_eq!(
            hub.try_publish("a", "bogus"),
            Err(UnknownKind("bogus".to_owned()))
        );
        assert_eq!(
            UnknownKind("bogus".to_owned()).to_string(),
            "Unknown hub signal kind: \"bogus\""
        );
        // The plain publish drops it and does not reach a subscriber.
        let subscription = hub.subscribe_all();
        hub.publish("a", "bogus");
        assert!(!waits(&subscription, 10).await);
    }

    #[tokio::test]
    async fn the_subscriber_is_removed_after_return_timeout_and_cancellation() {
        let hub = Hub::new();
        {
            let _subscription = hub.subscribe(["a"]);
            assert_eq!(hub.subscriber_count(), 1);
        }
        assert_eq!(hub.subscriber_count(), 0);
        {
            let subscription = hub.subscribe(["a"]);
            assert!(!waits(&subscription, 10).await);
        }
        assert_eq!(hub.subscriber_count(), 0);
        let (entered, mut inside) = tokio::sync::mpsc::channel::<()>(1);
        let waiter = tokio::spawn({
            let hub = hub.clone();
            async move {
                let subscription = hub.subscribe(["a"]);
                entered.send(()).await.unwrap();
                subscription.wait(Some(Duration::from_secs(30))).await;
            }
        });
        inside.recv().await.unwrap();
        assert_eq!(hub.subscriber_count(), 1);
        waiter.abort();
        let _ = waiter.await;
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn close_is_safe_to_call_twice() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        subscription.close();
        subscription.close();
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn publish_from_another_thread_wakes_the_waiter() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        let remote = hub.clone();
        std::thread::spawn(move || remote.publish("a", "terminal"));
        assert!(waits(&subscription, 2000).await);
    }

    #[tokio::test]
    async fn wake_interrupts_waiters_without_a_signal() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        let other = hub.subscribe(["b"]);
        hub.wake(Some("a"));
        assert!(waits(&subscription, 1000).await);
        assert!(subscription.drain().is_empty());
        assert!(!waits(&other, 10).await);
        hub.wake(None);
        assert!(waits(&other, 1000).await);
    }

    #[tokio::test]
    async fn clear_forgets_an_earlier_wake_up() {
        let hub = Hub::new();
        let subscription = hub.subscribe(["a"]);
        hub.publish("a", "queued");
        subscription.clear();
        assert!(!waits(&subscription, 10).await);
    }

    #[tokio::test]
    async fn progress_signals_wake_unfiltered_subscribers_not_job_waiters() {
        assert!(KINDS.contains(&"progress"));
        let hub = Hub::new();
        let overview = hub.subscribe_all();
        let job = hub.subscribe(["job-1"]);
        hub.publish("", "progress");
        assert!(waits(&overview, 1000).await);
        assert_eq!(overview.drain(), [(String::new(), "progress".to_owned())]);
        assert!(!waits(&job, 20).await);
        assert!(job.drain().is_empty());
    }

    #[tokio::test]
    async fn overflow_is_flagged_once_and_the_wake_stays_set() {
        let hub = Hub::new();
        let subscription = hub.subscribe_all();
        subscription.clear();
        for number in 0..=BACKLOG {
            hub.publish(&format!("job-{number}"), "queued");
        }
        assert!(waits(&subscription, 1000).await);
        let drained = subscription.drain();
        assert_eq!(drained.len(), BACKLOG);
        assert_eq!(drained[0].0, "job-1");
        assert!(subscription.take_overflow());
        assert!(!subscription.take_overflow());
    }

    #[tokio::test]
    async fn no_overflow_at_exactly_the_backlog() {
        let hub = Hub::new();
        let subscription = hub.subscribe_all();
        for number in 0..BACKLOG {
            hub.publish(&format!("job-{number}"), "queued");
        }
        assert_eq!(subscription.drain().len(), BACKLOG);
        assert!(!subscription.take_overflow());
    }
}
