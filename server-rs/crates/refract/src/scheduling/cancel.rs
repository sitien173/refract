//! Port of `server/src/refract/scheduling/cancel.py`: thread-safe cancellation with an awaitable waiter.

use refract_agent_cli::transport::CancelToken;

/// A cancel signal that any thread can set and any task can await. It stays set.
#[derive(Clone, Debug, Default)]
pub struct CancelEvent(CancelToken);

impl CancelEvent {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        self.0.cancel();
    }

    pub fn is_set(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Return once the event is set. The wake-up comes from `set`, never from polling.
    pub async fn wait_async(&self) {
        self.0.cancelled().await;
    }

    /// The token for the code that takes a `CancelToken`.
    pub fn token(&self) -> &CancelToken {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn wait_async_returns_when_set_from_another_thread() {
        let event = CancelEvent::new();
        assert!(!event.is_set());
        let remote = event.clone();
        let waiter = tokio::spawn(async move { remote.wait_async().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        std::thread::spawn({
            let event = event.clone();
            move || event.set()
        });
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(event.is_set());
    }

    #[tokio::test]
    async fn wait_async_returns_at_once_when_already_set() {
        let event = CancelEvent::new();
        event.set();
        tokio::time::timeout(Duration::from_secs(1), event.wait_async())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_dropped_waiter_leaves_the_event_usable() {
        let event = CancelEvent::new();
        let remote = event.clone();
        let waiter = tokio::spawn(async move { remote.wait_async().await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        waiter.abort();
        let _ = waiter.await;
        event.set();
        tokio::time::timeout(Duration::from_secs(1), event.wait_async())
            .await
            .unwrap();
    }
}
