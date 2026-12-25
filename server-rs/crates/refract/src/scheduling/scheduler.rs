//! Port of `server/src/refract/scheduling/scheduler.py`: the global worker pool with FIFO admission.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use refract_agent_cli::transport::BoxFuture;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

pub use crate::scheduling::cancel::CancelEvent;

/// Runs one job. The scheduler passes the job ID and the cancel event of the dispatch.
pub type RunJob = Arc<dyn Fn(String, CancelEvent) -> BoxFuture<'static, ()> + Send + Sync>;
/// Called with the job ID after the run callback returns.
pub type OnFinished = Arc<dyn Fn(&str) + Send + Sync>;
/// The sessions that jobs share: the project, the session, and the agent.
pub type SessionKey = Vec<String>;

/// What `cancel` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    Missing,
    Queued,
    Running,
}

impl CancelOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            CancelOutcome::Missing => "missing",
            CancelOutcome::Queued => "queued",
            CancelOutcome::Running => "running",
        }
    }
}

struct Dispatch {
    id: u64,
    job_id: String,
    session_key: Option<SessionKey>,
    cancel: CancelEvent,
    started: AtomicBool,
}

struct Task {
    dispatch: Arc<Dispatch>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Arc<Dispatch>>,
    current: HashMap<String, Arc<Dispatch>>,
    active: HashSet<u64>,
    tasks: HashMap<u64, Task>,
    busy_sessions: HashMap<SessionKey, u64>,
    closing: bool,
    started: bool,
    handle: Option<Handle>,
}

/// Admit queued jobs in FIFO order, at most `max_jobs` at a time.
///
/// A job whose session key is held by an admitted job stays queued and is skipped, so it never occupies a worker
/// slot.
pub struct ProjectScheduler {
    pub max_jobs: usize,
    run_job: RunJob,
    on_finished: Option<OnFinished>,
    state: Mutex<State>,
    next_id: AtomicU64,
    me: Weak<ProjectScheduler>,
}

impl ProjectScheduler {
    /// A scheduler. It fails when `max_jobs` is below 1.
    pub fn new(
        max_jobs: usize,
        run_job: RunJob,
        on_finished: Option<OnFinished>,
    ) -> Result<Arc<Self>, String> {
        if max_jobs < 1 {
            return Err("max_jobs must be positive".to_owned());
        }
        Ok(Arc::new_cyclic(|me| Self {
            max_jobs,
            run_job,
            on_finished,
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(0),
            me: me.clone(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn workers(&self) -> usize {
        if self.state().started {
            self.max_jobs
        } else {
            0
        }
    }

    pub fn active_jobs(&self) -> usize {
        self.state().active.len()
    }

    pub fn queued_jobs(&self) -> usize {
        self.state().queue.len()
    }

    /// The number of worker tasks that have not returned.
    pub fn task_count(&self) -> usize {
        self.state().tasks.len()
    }

    /// The number of jobs that the scheduler tracks, queued or admitted.
    pub fn current_count(&self) -> usize {
        self.state().current.len()
    }

    /// Whether the tracked dispatch of `job_id` has started its worker task. `None` when the job is not tracked.
    pub fn dispatch_started(&self, job_id: &str) -> Option<bool> {
        self.state()
            .current
            .get(job_id)
            .map(|dispatch| dispatch.started.load(Ordering::SeqCst))
    }

    pub async fn start(&self) {
        let mut state = self.state();
        state.closing = false;
        state.started = true;
        state.handle = Some(Handle::current());
        self.schedule(&mut state);
    }

    /// Queue one job for FIFO admission. Jobs that share a `session_key` run one at a time, in queue order.
    pub fn enqueue(&self, job_id: &str, session_key: Option<SessionKey>) {
        let mut state = self.state();
        if state.current.contains_key(job_id) {
            return;
        }
        let dispatch = Arc::new(Dispatch {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            job_id: job_id.to_owned(),
            session_key,
            cancel: CancelEvent::new(),
            started: AtomicBool::new(false),
        });
        state.current.insert(job_id.to_owned(), dispatch.clone());
        state.queue.push_back(dispatch);
        self.schedule(&mut state);
    }

    /// Cancel a queued job outright, or signal a running one.
    pub fn cancel(&self, job_id: &str) -> CancelOutcome {
        let mut state = self.state();
        let Some(dispatch) = state.current.get(job_id).cloned() else {
            return CancelOutcome::Missing;
        };
        if dispatch.started.load(Ordering::SeqCst) {
            dispatch.cancel.set();
            return CancelOutcome::Running;
        }
        self.release(&mut state, &dispatch);
        CancelOutcome::Queued
    }

    /// Release the admission slot at the terminal commit, before the run callback returns.
    pub fn complete(&self, job_id: &str) {
        let mut state = self.state();
        if let Some(dispatch) = state.current.get(job_id).cloned() {
            self.release(&mut state, &dispatch);
        }
    }

    /// Cancel every worker task, wait for them, and forget the queue. Queued jobs stay durable in SQLite and are
    /// queued again at the next start.
    pub async fn close(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut state = self.state();
            state.closing = true;
            // A task outlives its slot once `complete` runs, so cancel through the task map.
            for task in state.tasks.values() {
                task.dispatch.cancel.set();
            }
            state
                .tasks
                .values_mut()
                .filter_map(|task| task.handle.take())
                .collect()
        };
        for handle in handles {
            let _ = handle.await;
        }
        let mut state = self.state();
        state.started = false;
        state.queue.clear();
        state.current.clear();
        state.active.clear();
        state.tasks.clear();
        state.busy_sessions.clear();
    }

    /// Walk the queue in order. A job whose session is busy is skipped and keeps its place. The first job of each
    /// idle session reserves it. A reserved job starts only when a worker task is free, and a task stays a worker
    /// until its run callback returns. The walk never stops early: a reserved job can sit behind a skipped or
    /// unreservable one and still needs its start.
    fn schedule(&self, state: &mut State) {
        if state.closing || !state.started {
            return;
        }
        let waiting: Vec<Arc<Dispatch>> = state.queue.iter().cloned().collect();
        for dispatch in waiting {
            if !state.active.contains(&dispatch.id) {
                if state.active.len() >= self.max_jobs {
                    continue;
                }
                if let Some(key) = &dispatch.session_key
                    && state.busy_sessions.contains_key(key)
                {
                    continue;
                }
                state.active.insert(dispatch.id);
                if let Some(key) = &dispatch.session_key {
                    state.busy_sessions.insert(key.clone(), dispatch.id);
                }
            }
            if state.tasks.len() >= self.max_jobs {
                continue;
            }
            let (Some(handle), Some(scheduler)) = (state.handle.clone(), self.me.upgrade()) else {
                continue;
            };
            state.queue.retain(|queued| queued.id != dispatch.id);
            dispatch.started.store(true, Ordering::SeqCst);
            let worker = dispatch.clone();
            let task = handle.spawn(async move { scheduler.run(worker).await });
            state.tasks.insert(
                dispatch.id,
                Task {
                    dispatch,
                    handle: Some(task),
                },
            );
        }
    }

    fn release(&self, state: &mut State, dispatch: &Arc<Dispatch>) {
        state.queue.retain(|queued| queued.id != dispatch.id);
        state.active.remove(&dispatch.id);
        if let Some(key) = &dispatch.session_key
            && state.busy_sessions.get(key) == Some(&dispatch.id)
        {
            state.busy_sessions.remove(key);
        }
        if state
            .current
            .get(&dispatch.job_id)
            .is_some_and(|current| current.id == dispatch.id)
        {
            state.current.remove(&dispatch.job_id);
        }
        self.schedule(state);
    }

    async fn run(self: Arc<Self>, dispatch: Arc<Dispatch>) {
        let callback = tokio::spawn((self.run_job)(
            dispatch.job_id.clone(),
            dispatch.cancel.clone(),
        ));
        if let Err(error) = callback.await
            && error.is_panic()
        {
            tracing::error!(
                job_id = dispatch.job_id.as_str(),
                "Scheduled job callback failed"
            );
        }
        {
            let mut state = self.state();
            self.release(&mut state, &dispatch);
        }
        if let Some(on_finished) = &self.on_finished {
            on_finished(&dispatch.job_id);
        }
        let mut state = self.state();
        state.tasks.remove(&dispatch.id);
        self.schedule(&mut state);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use tokio::sync::{Notify, Semaphore};

    use super::*;

    type Calls = Arc<Mutex<Vec<String>>>;

    fn scheduler_with(
        max_jobs: usize,
        run: impl Fn(String, CancelEvent) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Arc<ProjectScheduler> {
        ProjectScheduler::new(max_jobs, Arc::new(run), None).unwrap()
    }

    fn recorder() -> (Calls, impl Fn(&str) + Clone) {
        let calls: Calls = Arc::default();
        let sink = calls.clone();
        (calls, move |job: &str| {
            sink.lock().unwrap().push(job.to_owned())
        })
    }

    async fn settled(scheduler: &ProjectScheduler) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while scheduler.task_count() > 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("every dispatched task returns");
    }

    async fn pause() {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }

    fn key(parts: [&str; 3]) -> Option<SessionKey> {
        Some(parts.iter().map(|part| (*part).to_owned()).collect())
    }

    #[test]
    fn max_jobs_must_be_positive() {
        let error = ProjectScheduler::new(0, Arc::new(|_, _| Box::pin(async {})), None).err();
        assert_eq!(error.as_deref(), Some("max_jobs must be positive"));
    }

    #[tokio::test]
    async fn jobs_run_concurrently_up_to_capacity() {
        let both_started = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let scheduler = scheduler_with(2, {
            let (both_started, release, active) =
                (both_started.clone(), release.clone(), active.clone());
            move |_, _| {
                let (both_started, release, active) =
                    (both_started.clone(), release.clone(), active.clone());
                Box::pin(async move {
                    if active.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                        both_started.notify_one();
                    }
                    let _ = release.acquire().await;
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("a1", None);
        scheduler.enqueue("a2", None);
        tokio::time::timeout(Duration::from_secs(1), both_started.notified())
            .await
            .unwrap();
        release.add_permits(2);
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn a_queued_cancel_removes_the_job_without_running_it() {
        let (calls, record) = recorder();
        let first_started = Arc::new(Notify::new());
        let release_first = Arc::new(Semaphore::new(0));
        let scheduler = scheduler_with(1, {
            let (first_started, release_first) = (first_started.clone(), release_first.clone());
            move |job, _| {
                record(&job);
                let (first_started, release_first) = (first_started.clone(), release_first.clone());
                Box::pin(async move {
                    if job == "a1" {
                        first_started.notify_one();
                        let _ = release_first.acquire().await;
                    }
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("a1", None);
        scheduler.enqueue("a2", None);
        first_started.notified().await;
        assert_eq!(scheduler.queued_jobs(), 1);
        assert_eq!(scheduler.cancel("a2").as_str(), "queued");
        assert_eq!(scheduler.queued_jobs(), 0);
        release_first.add_permits(1);
        settled(&scheduler).await;
        assert_eq!(*calls.lock().unwrap(), ["a1"]);
        assert_eq!(scheduler.current_count(), 0);
        scheduler.close().await;
    }

    #[tokio::test]
    async fn cancel_reports_missing_and_running() {
        let started = Arc::new(Notify::new());
        let seen: Arc<Mutex<Vec<CancelEvent>>> = Arc::default();
        let scheduler = scheduler_with(1, {
            let (started, seen) = (started.clone(), seen.clone());
            move |_, cancel| {
                let (started, seen) = (started.clone(), seen.clone());
                Box::pin(async move {
                    seen.lock().unwrap().push(cancel.clone());
                    started.notify_one();
                    cancel.wait_async().await;
                })
            }
        });
        scheduler.start().await;
        assert_eq!(scheduler.cancel("nope").as_str(), "missing");
        scheduler.enqueue("job", None);
        started.notified().await;
        assert_eq!(scheduler.cancel("job").as_str(), "running");
        assert!(seen.lock().unwrap()[0].is_set());
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn admission_is_fifo() {
        let (calls, record) = recorder();
        let scheduler = scheduler_with(1, move |job, _| {
            record(&job);
            Box::pin(tokio::task::yield_now())
        });
        for name in ["a", "b", "c"] {
            scheduler.enqueue(name, None);
        }
        scheduler.start().await;
        while scheduler.task_count() > 0 || scheduler.queued_jobs() > 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(*calls.lock().unwrap(), ["a", "b", "c"]);
        scheduler.close().await;
    }

    #[tokio::test]
    async fn close_cancels_running_keeps_queued_and_clears_the_bookkeeping() {
        let started = Arc::new(Notify::new());
        let scheduler = scheduler_with(1, {
            let started = started.clone();
            move |_, cancel| {
                let started = started.clone();
                Box::pin(async move {
                    started.notify_one();
                    cancel.wait_async().await;
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("running", None);
        scheduler.enqueue("queued", None);
        started.notified().await;
        scheduler.close().await;
        assert_eq!(scheduler.current_count(), 0);
        assert_eq!(scheduler.queued_jobs(), 0);
        assert_eq!(scheduler.task_count(), 0);
        assert_eq!(scheduler.workers(), 0);
    }

    #[tokio::test]
    async fn close_cancels_a_job_whose_slot_was_already_released() {
        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        let scheduler = scheduler_with(1, {
            let (started, cancelled) = (started.clone(), cancelled.clone());
            move |_, cancel| {
                let (started, cancelled) = (started.clone(), cancelled.clone());
                Box::pin(async move {
                    started.notify_one();
                    cancel.wait_async().await;
                    cancelled.store(true, Ordering::SeqCst);
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("job", None);
        started.notified().await;
        scheduler.complete("job");
        assert_eq!(scheduler.active_jobs(), 0);
        scheduler.close().await;
        assert!(cancelled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn global_capacity_queues_jobs_from_other_projects() {
        let first_started = Arc::new(Notify::new());
        let second_started = Arc::new(Notify::new());
        let release_first = Arc::new(Semaphore::new(0));
        let scheduler = scheduler_with(1, {
            let (first_started, second_started, release_first) = (
                first_started.clone(),
                second_started.clone(),
                release_first.clone(),
            );
            move |job, _| {
                let (first_started, second_started, release_first) = (
                    first_started.clone(),
                    second_started.clone(),
                    release_first.clone(),
                );
                Box::pin(async move {
                    if job == "first" {
                        first_started.notify_one();
                        let _ = release_first.acquire().await;
                    } else {
                        second_started.notify_one();
                    }
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("first", None);
        tokio::time::timeout(Duration::from_secs(1), first_started.notified())
            .await
            .unwrap();
        scheduler.enqueue("second", None);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), second_started.notified())
                .await
                .is_err()
        );
        release_first.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), second_started.notified())
            .await
            .unwrap();
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn the_scheduler_survives_a_panic_in_the_run_callback() {
        let second_started = Arc::new(Notify::new());
        let scheduler = scheduler_with(1, {
            let second_started = second_started.clone();
            move |job, _| {
                let second_started = second_started.clone();
                Box::pin(async move {
                    assert!(job != "fails", "injected callback failure");
                    second_started.notify_one();
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("fails", None);
        scheduler.enqueue("succeeds", None);
        tokio::time::timeout(Duration::from_secs(2), second_started.notified())
            .await
            .unwrap();
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn a_terminal_commit_reserves_the_next_job_but_the_worker_starts_it_after_the_callback_returns()
     {
        let first_started = Arc::new(Notify::new());
        let second_started = Arc::new(Notify::new());
        let allow_return = Arc::new(Semaphore::new(0));
        let scheduler = scheduler_with(1, {
            let (first_started, second_started, allow_return) = (
                first_started.clone(),
                second_started.clone(),
                allow_return.clone(),
            );
            move |job, _| {
                let (first_started, second_started, allow_return) = (
                    first_started.clone(),
                    second_started.clone(),
                    allow_return.clone(),
                );
                Box::pin(async move {
                    if job == "first" {
                        first_started.notify_one();
                        let _ = allow_return.acquire().await;
                    } else {
                        second_started.notify_one();
                    }
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("first", None);
        tokio::time::timeout(Duration::from_secs(1), first_started.notified())
            .await
            .unwrap();
        scheduler.complete("first");
        scheduler.enqueue("second", None);
        // The slot is free, so "second" holds the reservation, but the only worker is still in the first callback.
        assert_eq!(scheduler.active_jobs(), 1);
        assert_eq!(scheduler.dispatch_started("second"), Some(false));
        pause().await;
        assert_eq!(scheduler.dispatch_started("second"), Some(false));
        allow_return.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), second_started.notified())
            .await
            .unwrap();
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn an_old_dispatch_cleanup_does_not_release_a_requeued_job() {
        let first_started = Arc::new(Notify::new());
        let finish_old = Arc::new(Semaphore::new(0));
        let retry_started = Arc::new(Notify::new());
        let finish_retry = Arc::new(Semaphore::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let scheduler = scheduler_with(1, {
            let (first_started, finish_old, retry_started, finish_retry, calls) = (
                first_started.clone(),
                finish_old.clone(),
                retry_started.clone(),
                finish_retry.clone(),
                calls.clone(),
            );
            move |_, _| {
                let (first_started, finish_old, retry_started, finish_retry) = (
                    first_started.clone(),
                    finish_old.clone(),
                    retry_started.clone(),
                    finish_retry.clone(),
                );
                let number = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    if number == 1 {
                        first_started.notify_one();
                        let _ = finish_old.acquire().await;
                    } else {
                        retry_started.notify_one();
                        let _ = finish_retry.acquire().await;
                    }
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("retryable", None);
        tokio::time::timeout(Duration::from_secs(1), first_started.notified())
            .await
            .unwrap();
        scheduler.complete("retryable");
        scheduler.enqueue("retryable", None);
        finish_old.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), retry_started.notified())
            .await
            .unwrap();
        assert_eq!(scheduler.dispatch_started("retryable"), Some(true));
        assert_eq!(scheduler.active_jobs(), 1);
        finish_retry.add_permits(1);
        settled(&scheduler).await;
        scheduler.close().await;
    }

    #[tokio::test]
    async fn busy_session_waiters_do_not_starve_other_sessions() {
        let release = Arc::new(Semaphore::new(0));
        let (started, record) = recorder();
        let scheduler = scheduler_with(4, {
            let release = release.clone();
            move |job, _| {
                record(&job);
                let release = release.clone();
                Box::pin(async move {
                    if job.starts_with('s') {
                        let _ = release.acquire().await;
                    }
                })
            }
        });
        scheduler.start().await;
        for name in ["s1", "s2", "s3", "s4"] {
            scheduler.enqueue(name, key(["p", "s", "w"]));
        }
        scheduler.enqueue("t1", key(["p", "t", "w"]));
        pause().await;
        assert_eq!(*started.lock().unwrap(), ["s1", "t1"]);
        assert_eq!(scheduler.queued_jobs(), 3);
        assert_eq!(scheduler.cancel("s3").as_str(), "queued");
        release.add_permits(10);
        pause().await;
        assert_eq!(*started.lock().unwrap(), ["s1", "t1", "s2", "s4"]);
        scheduler.close().await;
    }

    #[tokio::test]
    async fn a_reserved_job_starts_behind_an_unreservable_session_waiter_when_a_worker_frees() {
        let release_a1 = Arc::new(Semaphore::new(0));
        let b_committed = Arc::new(Semaphore::new(0));
        let release_b = Arc::new(Semaphore::new(0));
        let (started, record) = recorder();
        let scheduler = scheduler_with(2, {
            let (release_a1, b_committed, release_b) =
                (release_a1.clone(), b_committed.clone(), release_b.clone());
            move |job, _| {
                record(&job);
                let (release_a1, b_committed, release_b) =
                    (release_a1.clone(), b_committed.clone(), release_b.clone());
                Box::pin(async move {
                    match job.as_str() {
                        "a1" => {
                            let _ = release_a1.acquire().await;
                        }
                        "b" => {
                            let _ = b_committed.acquire().await;
                            let _ = release_b.acquire().await;
                        }
                        _ => {}
                    }
                })
            }
        });
        scheduler.start().await;
        scheduler.enqueue("a1", key(["p", "a", "w"]));
        scheduler.enqueue("b", key(["p", "b", "w"]));
        pause().await;
        scheduler.enqueue("a2", key(["p", "a", "w"]));
        scheduler.enqueue("c", key(["p", "c", "w"]));
        pause().await;
        assert_eq!(*started.lock().unwrap(), ["a1", "b"]);
        // "b" commits: "c" takes the freed reservation, but the callback of "b" still holds the second worker.
        scheduler.complete("b");
        b_committed.add_permits(1);
        pause().await;
        assert_eq!(*started.lock().unwrap(), ["a1", "b"]);
        assert_eq!(scheduler.active_jobs(), 2);
        release_b.add_permits(1);
        pause().await;
        // "a2" waits behind the session lock of "a1". The reserved "c" starts without "a1" finishing.
        assert_eq!(*started.lock().unwrap(), ["a1", "b", "c"]);
        assert_eq!(scheduler.queued_jobs(), 1);
        release_a1.add_permits(1);
        pause().await;
        assert_eq!(*started.lock().unwrap(), ["a1", "b", "c", "a2"]);
        scheduler.close().await;
    }

    #[tokio::test]
    async fn on_finished_runs_after_the_callback_for_each_job() {
        let (finished, record) = recorder();
        let scheduler = ProjectScheduler::new(
            2,
            Arc::new(|_, _| Box::pin(tokio::task::yield_now())),
            Some(Arc::new(move |job| record(job))),
        )
        .unwrap();
        scheduler.start().await;
        scheduler.enqueue("a", None);
        scheduler.enqueue("b", None);
        settled(&scheduler).await;
        let mut seen = finished.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, ["a", "b"]);
        scheduler.close().await;
    }

    #[tokio::test]
    async fn enqueue_ignores_a_job_that_is_already_tracked() {
        let scheduler = scheduler_with(1, |_, cancel| {
            Box::pin(async move { cancel.wait_async().await })
        });
        scheduler.start().await;
        scheduler.enqueue("a", None);
        scheduler.enqueue("a", None);
        assert_eq!(scheduler.current_count(), 1);
        scheduler.close().await;
    }
}
