//! Port of `server/src/refract/runner/targets.py`: target capacity, session locks, selection, and the circuit
//! breaker.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use refract_agent_cli::transport::CancelToken;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::{Config, TargetConfig, utc_now};
use crate::models::{BreakerState, TargetView};
use crate::runner::drivers::{DriverOutcome, DriverResult, Drivers};
use crate::runner::planning::{ExecutionPlan, target_execution_key};
use crate::runner::{now_micros, parse_iso_micros};
use crate::store::health::FailureOptions;
use crate::store::{Database, StoreError};

type SessionKey = (String, String, String);

#[derive(Default)]
struct PoolState {
    target_semaphores: HashMap<String, Arc<Semaphore>>,
    target_active: HashMap<String, u64>,
    target_users: HashMap<String, u64>,
    // Jobs of one (project, session, agent) run one at a time, across all attempts and targets.
    session_locks: HashMap<SessionKey, Arc<Semaphore>>,
    session_users: HashMap<SessionKey, u64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Take one permit unless the cancel signal is set first or at the same time. A permit that races a cancel goes
/// back to the semaphore.
pub(crate) async fn acquire_target(
    semaphore: &Arc<Semaphore>,
    cancel: &CancelToken,
) -> Option<OwnedSemaphorePermit> {
    if cancel.is_cancelled() {
        return None;
    }
    tokio::select! {
        permit = semaphore.clone().acquire_owned() => {
            let permit = permit.ok()?;
            if cancel.is_cancelled() { None } else { Some(permit) }
        }
        () = cancel.cancelled() => None,
    }
}

/// One slot of a target for one attempt. Dropping it gives the slot back.
pub struct CapacityGuard {
    state: Arc<Mutex<PoolState>>,
    target_id: String,
    permit: Option<OwnedSemaphorePermit>,
    counted: bool,
}

impl Drop for CapacityGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if self.counted
            && let Some(active) = state.target_active.get_mut(&self.target_id)
        {
            *active = active.saturating_sub(1);
        }
        self.permit.take();
        release_capacity(&mut state, &self.target_id);
    }
}

fn release_capacity(state: &mut PoolState, target_id: &str) {
    let Some(users) = state.target_users.get_mut(target_id) else {
        return;
    };
    *users = users.saturating_sub(1);
    if *users == 0 {
        state.target_users.remove(target_id);
        state.target_semaphores.remove(target_id);
        state.target_active.remove(target_id);
    }
}

/// The session lock of one job. Dropping it releases the lock.
pub struct SessionGuard {
    state: Arc<Mutex<PoolState>>,
    key: SessionKey,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        drop_session_user(&self.state, &self.key, self.permit.take());
    }
}

fn drop_session_user(
    state: &Arc<Mutex<PoolState>>,
    key: &SessionKey,
    permit: Option<OwnedSemaphorePermit>,
) {
    drop(permit);
    let mut state = lock(state);
    if let Some(users) = state.session_users.get_mut(key) {
        *users = users.saturating_sub(1);
        if *users == 0 {
            state.session_users.remove(key);
            state.session_locks.remove(key);
        }
    }
}

/// Capacity, session locks, selection, and the circuit breaker of the targets.
pub struct TargetPool {
    config: RwLock<Arc<Config>>,
    pub database: Arc<Database>,
    pub drivers: Arc<dyn Drivers>,
    state: Arc<Mutex<PoolState>>,
    /// Plays the role of the one database thread of Python, so a health read and the write that follows it do not
    /// interleave with the same steps of another job.
    db_lock: tokio::sync::Mutex<()>,
    /// Tests run a step right after a probe goes back, as a rival job would.
    #[cfg(test)]
    release_hook: Mutex<Option<ReleaseHook>>,
}

#[cfg(test)]
pub(crate) type ReleaseHook = Arc<
    dyn Fn(String, String) -> refract_agent_cli::transport::BoxFuture<'static, ()> + Send + Sync,
>;

impl TargetPool {
    pub fn new(config: Arc<Config>, database: Arc<Database>, drivers: Arc<dyn Drivers>) -> Self {
        Self {
            config: RwLock::new(config),
            database,
            drivers,
            state: Arc::new(Mutex::new(PoolState::default())),
            db_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            release_hook: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_release_hook(&self, hook: ReleaseHook) {
        *lock(&self.release_hook) = Some(hook);
    }

    pub fn config(&self) -> Arc<Config> {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Adopt settings. Occupied capacity drains before it replaces its limit.
    pub fn refresh_configuration(&self, config: Arc<Config>) {
        *self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
        let mut state = lock(&self.state);
        let users = state.target_users.clone();
        state
            .target_semaphores
            .retain(|key, _| users.get(key).copied().unwrap_or(0) > 0);
    }

    /// The count of active attempts on a target.
    pub fn target_active(&self, target_id: &str) -> u64 {
        lock(&self.state)
            .target_active
            .get(target_id)
            .copied()
            .unwrap_or(0)
    }

    /// Mark `count` attempts as active on a target. Tests use it to fill a target.
    pub fn set_target_active(&self, target_id: &str, count: u64) {
        lock(&self.state)
            .target_active
            .insert(target_id.to_owned(), count);
    }

    /// The keys of the session locks in use.
    #[cfg(test)]
    pub(crate) fn session_lock_keys(&self) -> Vec<SessionKey> {
        lock(&self.state).session_locks.keys().cloned().collect()
    }

    /// The number of session locks in use.
    pub fn session_lock_count(&self) -> (usize, usize) {
        let state = lock(&self.state);
        (state.session_locks.len(), state.session_users.len())
    }

    pub(crate) async fn release_probe(&self, target_key: &str, job_id: &str) {
        if let Err(error) = self.database.release_target_probe(target_key, job_id).await {
            tracing::warn!(error = %error, "Failed to release target probe");
        }
        #[cfg(test)]
        {
            let hook = lock(&self.release_hook).clone();
            if let Some(hook) = hook {
                hook(target_key.to_owned(), job_id.to_owned()).await;
            }
        }
    }

    /// Update the health of a target from the result of an attempt.
    pub(crate) async fn update_target_health(
        &self,
        result: &DriverResult,
        target_key: &str,
        held_probe: bool,
        job_id: &str,
    ) -> Result<(), StoreError> {
        if matches!(
            result.outcome,
            DriverOutcome::Cancelled | DriverOutcome::RequestFatal
        ) || result.error_code == "context_overflow"
        {
            return Ok(());
        }
        match result.outcome {
            DriverOutcome::TargetFatal => {
                self.record_failure(target_key, job_id, true, false).await
            }
            DriverOutcome::Retryable => {
                self.record_failure(target_key, job_id, false, held_probe)
                    .await
            }
            _ => Ok(()),
        }
    }

    /// Targets of `target_ids`, in order, that are available and have a closed circuit. It claims nothing.
    pub async fn eligible_targets(
        &self,
        target_ids: &[String],
        plan: &ExecutionPlan,
    ) -> Result<Vec<String>, StoreError> {
        let _serial = self.db_lock.lock().await;
        let now = now_micros();
        let mut eligible = Vec::new();
        for target_id in target_ids {
            let target = plan.target(target_id);
            let health = self
                .database
                .target_health(&target_execution_key(target))
                .await?;
            if self.drivers.available(target)
                && !Self::is_circuit_open(&health.circuit_open_until, now, &health.probe_job_id)
            {
                eligible.push(target_id.clone());
            }
        }
        Ok(eligible)
    }

    /// Admit a target the job already ran on for another attempt: (admitted, holds the half-open probe).
    pub async fn readmit_target(
        &self,
        target: &TargetConfig,
        job_id: &str,
    ) -> Result<(bool, bool), StoreError> {
        let _serial = self.db_lock.lock().await;
        let mut claimed = Vec::new();
        let key = target_execution_key(target);
        let admitted = self
            .admit_target(target, &key, now_micros(), job_id, &mut claimed)
            .await?;
        Ok((admitted, !claimed.is_empty()))
    }

    /// Take one slot of the target for an attempt. `None` when the job is cancelled first.
    pub async fn enter_capacity(
        &self,
        target: &TargetConfig,
        cancel: &CancelToken,
    ) -> Option<CapacityGuard> {
        let semaphore = {
            let mut state = lock(&self.state);
            let semaphore = state
                .target_semaphores
                .entry(target.id.clone())
                .or_insert_with(|| Arc::new(Semaphore::new(target.max_concurrency as usize)))
                .clone();
            *state.target_users.entry(target.id.clone()).or_insert(0) += 1;
            state.target_active.entry(target.id.clone()).or_insert(0);
            semaphore
        };
        // The guard exists before the wait, so a cancel or a dropped future still gives the user count back.
        let mut guard = CapacityGuard {
            state: self.state.clone(),
            target_id: target.id.clone(),
            permit: None,
            counted: false,
        };
        let permit = acquire_target(&semaphore, cancel).await?;
        guard.permit = Some(permit);
        *lock(&self.state)
            .target_active
            .entry(target.id.clone())
            .or_insert(0) += 1;
        guard.counted = true;
        Some(guard)
    }

    /// Hold the session lock for a whole job. `None` when the job is cancelled before it was taken.
    pub async fn hold_session(
        &self,
        project_id: &str,
        session: &str,
        agent: &str,
        cancel: &CancelToken,
    ) -> Option<SessionGuard> {
        let key = (project_id.to_owned(), session.to_owned(), agent.to_owned());
        let lock_semaphore = {
            let mut state = lock(&self.state);
            let semaphore = state
                .session_locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Semaphore::new(1)))
                .clone();
            *state.session_users.entry(key.clone()).or_insert(0) += 1;
            semaphore
        };
        let mut guard = SessionGuard {
            state: self.state.clone(),
            key,
            permit: None,
        };
        guard.permit = Some(acquire_target(&lock_semaphore, cancel).await?);
        Some(guard)
    }

    /// Select the first admissible target with free capacity, else the first admissible one. The count is the
    /// number of targets that were rejected.
    pub async fn select_target(
        &self,
        target_ids: &[String],
        plan: &ExecutionPlan,
        job_id: &str,
    ) -> Result<(Option<TargetConfig>, usize), StoreError> {
        let _serial = self.db_lock.lock().await;
        let now = now_micros();
        let mut healthy: Vec<&TargetConfig> = Vec::new();
        let mut claimed_probes = Vec::new();
        let mut rejected = 0;
        for target_id in target_ids {
            let target = plan.target(target_id);
            let target_key = target_execution_key(target);
            if !self
                .admit_target(target, &target_key, now, job_id, &mut claimed_probes)
                .await?
            {
                rejected += 1;
                continue;
            }
            healthy.push(target);
            if self.target_active(&target.id) < target.max_concurrency {
                self.release_unselected_probes(&claimed_probes, &target_key, job_id)
                    .await?;
                return Ok((Some(target.clone()), rejected));
            }
        }
        let Some(selected) = healthy.first() else {
            return Ok((None, rejected));
        };
        self.release_unselected_probes(&claimed_probes, &target_execution_key(selected), job_id)
            .await?;
        Ok((Some((*selected).clone()), rejected))
    }

    async fn admit_target(
        &self,
        target: &TargetConfig,
        target_key: &str,
        now: i128,
        job_id: &str,
        claimed_probes: &mut Vec<String>,
    ) -> Result<bool, StoreError> {
        let health = self.database.target_health(target_key).await?;
        let open_until = health.circuit_open_until.as_str();
        let half_open = !open_until.is_empty()
            && parse_iso_micros(open_until).is_some_and(|until| until <= now)
            && health.probe_job_id.is_empty();
        if Self::is_circuit_open(open_until, now, &health.probe_job_id)
            || !self.drivers.available(target)
        {
            return Ok(false);
        }
        if half_open {
            if job_id.is_empty()
                || !self
                    .database
                    .claim_target_probe(target_key, job_id, &utc_now())
                    .await?
            {
                return Ok(false);
            }
            claimed_probes.push(target_key.to_owned());
        }
        Ok(true)
    }

    async fn release_unselected_probes(
        &self,
        claimed_probes: &[String],
        selected_key: &str,
        job_id: &str,
    ) -> Result<(), StoreError> {
        for claimed_key in claimed_probes {
            if claimed_key != selected_key {
                self.database
                    .release_target_probe(claimed_key, job_id)
                    .await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn record_failure(
        &self,
        target_key: &str,
        job_id: &str,
        immediate: bool,
        failed_probe: bool,
    ) -> Result<(), StoreError> {
        let _serial = self.db_lock.lock().await;
        let config = self.config();
        self.database
            .record_target_failure(
                target_key,
                "",
                FailureOptions {
                    threshold: config.breaker_failure_threshold as i64,
                    base_cooldown_s: config.breaker_base_cooldown_s as i64,
                    max_cooldown_s: config.breaker_max_cooldown_s as i64,
                    failed_probe,
                    immediate,
                    job_id: Some(job_id),
                },
            )
            .await
            .map(|_| ())
    }

    /// True while a probe runs or the cool-down has not passed. An unreadable time counts as closed.
    pub fn is_circuit_open(value: &str, now: i128, probe_job_id: &str) -> bool {
        if !probe_job_id.is_empty() {
            return true;
        }
        if value.is_empty() {
            return false;
        }
        parse_iso_micros(value).is_some_and(|until| until > now)
    }

    /// The views of targets with their health.
    pub async fn views(&self, targets: &[TargetConfig]) -> Result<Vec<TargetView>, StoreError> {
        let now = now_micros();
        let mut result = Vec::new();
        for target in targets {
            let health = self
                .database
                .target_health(&target_execution_key(target))
                .await?;
            let open_until = health.circuit_open_until.clone();
            let probing = !health.probe_job_id.is_empty();
            let breaker_state = if probing {
                BreakerState::HalfOpen
            } else if open_until.is_empty() {
                BreakerState::Closed
            } else if Self::is_circuit_open(&open_until, now, "") {
                BreakerState::Open
            } else {
                BreakerState::HalfOpen
            };
            result.push(TargetView {
                id: target.id.clone(),
                model: target.model.clone(),
                backend: String::new(),
                max_concurrency: target.max_concurrency as i64,
                active: self.target_active(&target.id) as i64,
                healthy: self.drivers.available(target)
                    && !Self::is_circuit_open(&open_until, now, ""),
                circuit_open_until: open_until,
                breaker_state,
                cooldown_s: health.cooldown_s,
                probing,
            });
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::config::RetryPolicy;
    use crate::runner::attempts::harness::*;
    use crate::runner::drivers::AttemptRequest;
    use crate::runner::jobs::JobOutcome;
    use crate::runner::planning::resolve_execution_plan;
    use crate::runner::submission::SubmitRequest;

    const PAST: &str = "2000-01-01T00:00:00+00:00";

    fn rate_limit_once() -> RetryPolicy {
        RetryPolicy {
            attempts: 1,
            codes: vec!["rate_limit".to_owned()],
            patterns: Vec::new(),
        }
    }

    fn retrying(id: &str) -> TargetConfig {
        let mut target = target(id);
        target.retry = rate_limit_once();
        target
    }

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Fail the test instead of hanging when an event never comes.
    async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), future)
            .await
            .expect("the event never happened")
    }

    async fn half_open(database: &Arc<Database>, target: &TargetConfig) -> String {
        let key = target_execution_key(target);
        let row_key = key.clone();
        database
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES (?, 1, ?, 60, '')",
                    rusqlite::params![row_key, PAST],
                )
            })
            .await
            .unwrap();
        key
    }

    async fn claim(database: &Arc<Database>, key: &str, job_id: &str) -> bool {
        database
            .claim_target_probe(key, job_id, &utc_now())
            .await
            .unwrap()
    }

    async fn probe_owner(database: &Arc<Database>, key: &str) -> String {
        database.target_health(key).await.unwrap().probe_job_id
    }

    fn session_users(pool: &TargetPool) -> u64 {
        lock(&pool.state).session_users.values().sum()
    }

    async fn wait_for_session_users(pool: &TargetPool, count: u64) {
        within(async {
            while session_users(pool) != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    async fn state_of(fixture: &Fixture, job_id: &str) -> String {
        fixture
            .database()
            .job(job_id)
            .await
            .unwrap()
            .unwrap()
            .state
            .to_string()
    }

    // test_target_capacity.py: the wait for a slot.

    #[tokio::test]
    async fn waiting_capacity_cancellation_preserves_the_permit() {
        let semaphore = Arc::new(Semaphore::new(0));
        let cancel = CancelToken::new();
        let waiting = {
            let (semaphore, cancel) = (semaphore.clone(), cancel.clone());
            tokio::spawn(async move { acquire_target(&semaphore, &cancel).await })
        };
        tokio::task::yield_now().await;
        cancel.cancel();

        assert!(within(waiting).await.unwrap().is_none());

        semaphore.add_permits(1);
        let permit = within(semaphore.clone().acquire_owned()).await.unwrap();
        assert_eq!(semaphore.available_permits(), 0);
        drop(permit);
    }

    #[tokio::test]
    async fn simultaneous_capacity_and_cancellation_returns_the_permit() {
        // The select picks a ready branch at random, so repeat the race.
        for _ in 0..32 {
            let semaphore = Arc::new(Semaphore::new(0));
            let cancel = CancelToken::new();
            let waiting = {
                let (semaphore, cancel) = (semaphore.clone(), cancel.clone());
                tokio::spawn(async move { acquire_target(&semaphore, &cancel).await })
            };
            tokio::task::yield_now().await;
            semaphore.add_permits(1);
            cancel.cancel();

            assert!(within(waiting).await.unwrap().is_none());

            let permit = within(semaphore.clone().acquire_owned()).await.unwrap();
            assert_eq!(semaphore.available_permits(), 0);
            drop(permit);
        }
    }

    #[tokio::test]
    async fn a_cancel_that_is_set_before_the_wait_takes_no_permit() {
        let semaphore = Arc::new(Semaphore::new(1));
        let cancel = CancelToken::new();
        cancel.cancel();

        assert!(acquire_target(&semaphore, &cancel).await.is_none());

        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn aborting_the_capacity_task_does_not_leak_the_permit() {
        let semaphore = Arc::new(Semaphore::new(1));
        let waiting = {
            let semaphore = semaphore.clone();
            tokio::spawn(async move { acquire_target(&semaphore, &CancelToken::new()).await })
        };
        waiting.abort();
        assert!(within(waiting).await.unwrap_err().is_cancelled());

        let permit = within(semaphore.clone().acquire_owned()).await.unwrap();
        assert_eq!(semaphore.available_permits(), 0);
        drop(permit);
    }

    #[tokio::test]
    async fn an_acquired_permit_goes_back_when_it_is_dropped() {
        let semaphore = Arc::new(Semaphore::new(1));

        let permit = acquire_target(&semaphore, &CancelToken::new()).await;

        assert!(permit.is_some());
        assert_eq!(semaphore.available_permits(), 0);
        drop(permit);
        assert_eq!(semaphore.available_permits(), 1);
    }

    // test_target_capacity.py: selection and probes.

    #[tokio::test]
    async fn a_full_first_target_records_no_fallback_attempt() {
        let mut full = target("full");
        full.max_concurrency = 1;
        let drivers = ScriptedDrivers::of(vec![ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![full, target("available")]).await;
        let pool = &fixture.ctx.executor.pool;
        pool.set_target_active("full", 1);
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();

        let (selected, rejected) = pool
            .select_target(&ids(&["full", "available"]), &plan, "")
            .await
            .unwrap();

        assert_eq!(selected.unwrap().id, "available");
        assert_eq!(rejected, 0);
        let ran = fixture.go().await;
        assert_eq!(ran.state(), "succeeded");
        assert_eq!(drivers.call_targets(), ["available"]);
        assert!(!ran.reasons().contains(&"fallback".to_owned()));
    }

    #[tokio::test]
    async fn a_concurrent_probe_during_retries_cannot_take_the_probe() {
        let primary = retrying("primary");
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![primary.clone()]).await;
        half_open(fixture.database(), &primary).await;
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        {
            let executor = fixture.ctx.executor.clone();
            let config = fixture.config.clone();
            let (admitted, calls) = (admitted.clone(), calls.clone());
            drivers.set_after(Arc::new(move |_target| {
                let (executor, config) = (executor.clone(), config.clone());
                let (admitted, calls) = (admitted.clone(), calls.clone());
                Box::pin(async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        let plan = resolve_execution_plan("worker", &config, "balanced").unwrap();
                        let result = executor
                            .pool
                            .select_target(&ids(&["primary"]), &plan, "job-2")
                            .await
                            .unwrap();
                        lock(&admitted).push((result.0.map(|target| target.id), result.1));
                    }
                })
            }));
        }

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(*lock(&admitted), [(None, 1)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_project_jobs_run_concurrently_but_serialize_per_session() {
        let gate = Arc::new(Semaphore::new(0));
        let respond: crate::runner::attempts::harness::Respond =
            Arc::new(|request: &AttemptRequest| {
                let name = ["a1", "a2", "b1"]
                    .into_iter()
                    .find(|name| request.prompt.contains(&format!("job {name}")))
                    .expect("a known prompt");
                let session = if request.session_id.is_empty() {
                    format!("sid-{name}")
                } else {
                    request.session_id.clone()
                };
                DriverResult::new(DriverOutcome::Success, session, "done", "", "")
            });
        let steps = (0..3)
            .map(|_| Step {
                respond: Some(respond.clone()),
                ..Step::gated(ok(), &gate)
            })
            .collect();
        let drivers = ScriptedDrivers::new(steps);
        let mut primary = target("primary");
        primary.max_concurrency = 3;
        let fixture = Arc::new(Fixture::new(drivers.clone(), vec![primary]).await);
        let mut ids_by_name = Vec::new();
        for (name, session) in [("a1", "a"), ("b1", "b"), ("a2", "a")] {
            let request = SubmitRequest {
                agent: "advise".to_owned(),
                prompt: format!("job {name}"),
                ..fixture.session_request(session)
            };
            ids_by_name.push(fixture.submit_job(request).await);
        }
        let cancel = CancelToken::new();
        // The jobs queue in submission order, as the scheduler of the daemon starts them.
        let mut handles = Vec::new();
        for (index, job_id) in ids_by_name.iter().enumerate() {
            handles.push(fixture.spawn_job(job_id, &cancel));
            wait_for_session_users(&fixture.ctx.executor.pool, index as u64 + 1).await;
            if index < 2 {
                within(drivers.started.notified()).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut running: Vec<String> = drivers
            .prompts()
            .iter()
            .map(|prompt| {
                ["a1", "a2", "b1"]
                    .into_iter()
                    .find(|name| prompt.contains(&format!("job {name}")))
                    .unwrap()
                    .to_owned()
            })
            .collect();
        running.sort();
        assert_eq!(running, ["a1", "b1"]);

        gate.close();
        for (job_id, handle) in ids_by_name.iter().zip(handles) {
            within(handle).await.unwrap();
            assert_eq!(state_of(&fixture, job_id).await, "succeeded");
        }
        let mut resumed = std::collections::BTreeMap::new();
        for (prompt, (_, session)) in drivers.prompts().into_iter().zip(drivers.calls()) {
            let name = ["a1", "a2", "b1"]
                .into_iter()
                .find(|name| prompt.contains(&format!("job {name}")))
                .unwrap();
            resumed.insert(name, session);
        }
        assert_eq!(
            resumed,
            std::collections::BTreeMap::from([
                ("a1", String::new()),
                ("a2", "sid-a1".to_owned()),
                ("b1", String::new()),
            ])
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_waiters_do_not_block_other_sessions_at_full_capacity() {
        let gate = Arc::new(Semaphore::new(0));
        // The first call is the first job of session s. The second call is the job of session t.
        let drivers = ScriptedDrivers::new(vec![Step::gated(ok(), &gate), Step::new(ok())]);
        let mut primary = target("primary");
        primary.max_concurrency = 4;
        let fixture = Arc::new(Fixture::new(drivers.clone(), vec![primary]).await);
        let mut waiting = Vec::new();
        for number in 0..4 {
            let request = SubmitRequest {
                agent: "advise".to_owned(),
                prompt: format!("session s {number}"),
                ..fixture.session_request("s")
            };
            waiting.push(fixture.submit_job(request).await);
        }
        let cancel = CancelToken::new();
        let mut waiting_handles = Vec::new();
        for (index, job_id) in waiting.iter().enumerate() {
            waiting_handles.push(fixture.spawn_job(job_id, &cancel));
            wait_for_session_users(&fixture.ctx.executor.pool, index as u64 + 1).await;
        }
        within(drivers.started.notified()).await;

        let other = fixture
            .submit_job(SubmitRequest {
                agent: "advise".to_owned(),
                prompt: "session t".to_owned(),
                ..fixture.session_request("t")
            })
            .await;
        let other_handle = fixture.spawn_job(&other, &cancel);
        within(drivers.started.notified()).await;

        assert_eq!(
            drivers
                .prompts()
                .iter()
                .filter(|prompt| prompt.contains("session s"))
                .count(),
            1
        );
        within(other_handle).await.unwrap();
        assert_eq!(state_of(&fixture, &other).await, "succeeded");
        gate.close();
        for (job_id, handle) in waiting.iter().zip(waiting_handles) {
            within(handle).await.unwrap();
            assert_eq!(state_of(&fixture, job_id).await, "succeeded");
        }
    }

    // test_session_lock.py

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_session_jobs_serialize_across_targets_and_the_second_stays_queued() {
        let gate = Arc::new(Semaphore::new(0));
        let drivers = ScriptedDrivers::new(vec![Step::gated(ok(), &gate)]);
        let fixture =
            Arc::new(Fixture::new(drivers.clone(), vec![target("one"), target("two")]).await);
        let request = |prompt: &str| SubmitRequest {
            agent: "advise".to_owned(),
            prompt: prompt.to_owned(),
            ..fixture.session_request("s")
        };
        let first = fixture.submit_job(request("first")).await;
        let cancel = CancelToken::new();
        let first_handle = fixture.spawn_job(&first, &cancel);
        within(drivers.started.notified()).await;
        let second = fixture.submit_job(request("second")).await;
        let second_handle = fixture.spawn_job(&second, &cancel);
        wait_for_session_users(&fixture.ctx.executor.pool, 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert_eq!(state_of(&fixture, &second).await, "queued");
        assert_eq!(drivers.prompts().len(), 1);
        assert!(drivers.prompts()[0].contains("first"));
        assert!(
            fixture
                .database()
                .job_attempts(&second)
                .await
                .unwrap()
                .is_empty()
        );

        gate.close();
        within(first_handle).await.unwrap();
        within(second_handle).await.unwrap();
        assert_eq!(state_of(&fixture, &first).await, "succeeded");
        assert_eq!(state_of(&fixture, &second).await, "succeeded");
        let prompts = drivers.prompts();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[0].contains("first") && prompts[1].contains("second"));
        assert_eq!(fixture.ctx.executor.pool.session_lock_count(), (0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_of_a_job_waiting_on_its_session_leaves_it_queued_and_frees_the_lock() {
        // Python also moves the job to "cancelled" through Runtime.cancel_job. That owner is Phase 12, so the
        // job runner reports Skipped and keeps the queued row.
        let gate = Arc::new(Semaphore::new(0));
        let drivers = ScriptedDrivers::new(vec![Step::gated(ok(), &gate)]);
        let fixture =
            Arc::new(Fixture::new(drivers.clone(), vec![target("one"), target("two")]).await);
        let request = |prompt: &str| SubmitRequest {
            agent: "advise".to_owned(),
            prompt: prompt.to_owned(),
            ..fixture.session_request("s")
        };
        let first = fixture.submit_job(request("first")).await;
        let first_handle = fixture.spawn_job(&first, &CancelToken::new());
        within(drivers.started.notified()).await;
        let second = fixture.submit_job(request("second")).await;
        let second_cancel = CancelToken::new();
        let second_handle = fixture.spawn_job(&second, &second_cancel);
        wait_for_session_users(&fixture.ctx.executor.pool, 2).await;

        second_cancel.cancel();

        assert!(matches!(
            within(second_handle).await.unwrap(),
            JobOutcome::Skipped
        ));
        assert_eq!(state_of(&fixture, &second).await, "queued");
        assert_eq!(session_users(&fixture.ctx.executor.pool), 1);
        gate.close();
        within(first_handle).await.unwrap();
        assert_eq!(state_of(&fixture, &first).await, "succeeded");
        assert_eq!(fixture.ctx.executor.pool.session_lock_count(), (0, 0));
        assert_eq!(drivers.prompts().len(), 1);
    }

    #[tokio::test]
    async fn the_session_lock_is_per_project_session_and_agent() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let pool = &fixture.ctx.executor.pool;
        let cancel = CancelToken::new();

        let first = pool.hold_session("p", "s", "worker", &cancel).await;
        let other_session = pool.hold_session("p", "t", "worker", &cancel).await;
        let other_agent = pool.hold_session("p", "s", "advise", &cancel).await;
        let other_project = pool.hold_session("q", "s", "worker", &cancel).await;

        assert!(
            first.is_some()
                && other_session.is_some()
                && other_agent.is_some()
                && other_project.is_some()
        );
        assert_eq!(pool.session_lock_count(), (4, 4));
        drop((first, other_session, other_agent, other_project));
        assert_eq!(pool.session_lock_count(), (0, 0));
    }

    #[tokio::test]
    async fn a_cancel_while_waiting_for_the_session_returns_none_and_counts_no_user() {
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![target("a")]).await;
        let pool = &fixture.ctx.executor.pool;
        let held = pool
            .hold_session("p", "s", "worker", &CancelToken::new())
            .await
            .unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();

        assert!(
            pool.hold_session("p", "s", "worker", &cancel)
                .await
                .is_none()
        );

        assert_eq!(pool.session_lock_count(), (1, 1));
        drop(held);
        assert_eq!(pool.session_lock_count(), (0, 0));
    }

    // test_probe_ownership.py

    #[tokio::test]
    async fn a_second_job_cannot_claim_the_probe_during_a_retry() {
        let a = retrying("a");
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![a.clone()]).await;
        let key = half_open(fixture.database(), &a).await;
        let observed = Arc::new(Mutex::new(Vec::new()));
        {
            let database = fixture.database().clone();
            let (key, observed) = (key.clone(), observed.clone());
            drivers.set_after(Arc::new(move |_target| {
                let (database, key, observed) = (database.clone(), key.clone(), observed.clone());
                Box::pin(async move {
                    let owner = probe_owner(&database, &key).await;
                    let rival = claim(&database, &key, "rival-job").await;
                    lock(&observed).push((owner, rival));
                })
            }));
        }

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.reasons(), ["initial", "retry"]);
        let job = ran.job_id.clone();
        assert_eq!(*lock(&observed), [(job.clone(), false), (job, false)]);
        assert_eq!(probe_owner(fixture.database(), &key).await, "");
    }

    /// Half-open the target, and hand the probe to a rival the moment the first attempt releases it.
    async fn steal_after_release(fixture: &Fixture, target: &TargetConfig) -> String {
        let key = half_open(fixture.database(), target).await;
        let database = fixture.database().clone();
        let done = Arc::new(AtomicUsize::new(0));
        let watched = key.clone();
        fixture
            .ctx
            .executor
            .pool
            .set_release_hook(Arc::new(move |released, _job_id| {
                let (database, done, watched) = (database.clone(), done.clone(), watched.clone());
                Box::pin(async move {
                    if released == watched && done.fetch_add(1, Ordering::SeqCst) == 0 {
                        assert!(claim(&database, &watched, "rival-job").await);
                    }
                })
            }));
        key
    }

    #[tokio::test]
    async fn a_retry_is_not_run_when_another_job_took_the_probe_between_attempts() {
        let a = retrying("a");
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![a.clone(), target("b")]).await;
        steal_after_release(&fixture, &a).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "succeeded");
        assert_eq!(ran.steps(), pairs(&[("initial", "a"), ("fallback", "b")]));
        assert_eq!(drivers.call_targets(), ["a", "b"]);
    }

    #[tokio::test]
    async fn a_retry_with_no_fallback_finishes_when_the_probe_is_gone() {
        let a = retrying("a");
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers.clone(), vec![a.clone()]).await;
        steal_after_release(&fixture, &a).await;

        let ran = fixture.go().await;

        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.reasons(), ["initial"]);
        assert_eq!(drivers.calls().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_readmission_keeps_the_probe_of_a_running_rival() {
        let a = retrying("a");
        let drivers = ScriptedDrivers::of(vec![transient(), ok()]);
        let fixture = Fixture::new(drivers, vec![a.clone()]).await;
        let key = steal_after_release(&fixture, &a).await;

        let ran = fixture.go().await;

        // Rival B claimed the probe when A released it and is still running: A has finished.
        assert_eq!(ran.state(), "failed");
        assert_eq!(ran.reasons(), ["initial"]);
        let database = fixture.database();
        assert_eq!(probe_owner(database, &key).await, "rival-job");
        assert!(!claim(database, &key, "job-c").await);
        assert_eq!(
            fixture
                .ctx
                .executor
                .pool
                .readmit_target(&a, "job-c")
                .await
                .unwrap(),
            (false, false)
        );
        assert_eq!(probe_owner(database, &key).await, "rival-job");
        database
            .release_target_probe(&key, "rival-job")
            .await
            .unwrap();
        assert_eq!(probe_owner(database, &key).await, "");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_running_rival_job_keeps_its_probe_when_the_other_job_fails() {
        let mut a = retrying("a");
        a.max_concurrency = 2;
        let gates = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
        let drivers = ScriptedDrivers::new(vec![
            Step::gated(fatal(), &gates[0]),
            Step::gated(ok(), &gates[1]),
        ]);
        let fixture = Arc::new(Fixture::new(drivers.clone(), vec![a.clone()]).await);
        let key = target_execution_key(&a);
        let cancel = CancelToken::new();
        let job_a = fixture
            .submit_job(fixture.session_request("session-a"))
            .await;
        let handle_a = fixture.spawn_job(&job_a, &cancel);
        within(drivers.started.notified()).await;

        // The circuit becomes half-open while A runs, so B takes the probe and A does not hold it.
        half_open(fixture.database(), &a).await;
        let job_b = fixture
            .submit_job(fixture.session_request("session-b"))
            .await;
        let handle_b = fixture.spawn_job(&job_b, &cancel);
        within(drivers.started.notified()).await;
        assert_eq!(probe_owner(fixture.database(), &key).await, job_b);

        gates[0].close();
        within(handle_a).await.unwrap();
        assert_eq!(state_of(&fixture, &job_a).await, "failed");
        let health = fixture.database().target_health(&key).await.unwrap();
        assert!(parse_iso_micros(&health.circuit_open_until).unwrap() > now_micros());
        assert_eq!(health.probe_job_id, job_b);
        assert_eq!(state_of(&fixture, &job_b).await, "running");

        gates[1].close();
        within(handle_b).await.unwrap();
        assert_eq!(state_of(&fixture, &job_b).await, "succeeded");
        let health = fixture.database().target_health(&key).await.unwrap();
        assert_eq!(
            (
                health.probe_job_id.as_str(),
                health.circuit_open_until.as_str()
            ),
            ("", "")
        );
    }

    // Behavior of targets.py that the tests above use.

    #[test]
    fn a_circuit_is_open_while_a_probe_runs_or_the_cool_down_lasts() {
        let now = now_micros();
        assert!(TargetPool::is_circuit_open("", now, "job"));
        assert!(!TargetPool::is_circuit_open("", now, ""));
        assert!(TargetPool::is_circuit_open(
            "2999-01-01T00:00:00+00:00",
            now,
            ""
        ));
        assert!(!TargetPool::is_circuit_open(PAST, now, ""));
        assert!(!TargetPool::is_circuit_open("not a time", now, ""));
    }

    #[tokio::test]
    async fn selection_releases_the_probes_it_did_not_pick() {
        let (mut x, y) = (target("x"), target("y"));
        x.max_concurrency = 1;
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![x.clone(), y.clone()]).await;
        let pool = &fixture.ctx.executor.pool;
        let x_key = half_open(fixture.database(), &x).await;
        let y_key = half_open(fixture.database(), &y).await;
        pool.set_target_active("x", 1);
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();

        let (selected, rejected) = pool
            .select_target(&ids(&["x", "y"]), &plan, "job-1")
            .await
            .unwrap();

        assert_eq!((selected.unwrap().id, rejected), ("y".to_owned(), 0));
        assert_eq!(probe_owner(fixture.database(), &x_key).await, "");
        assert_eq!(probe_owner(fixture.database(), &y_key).await, "job-1");
    }

    #[tokio::test]
    async fn selection_without_a_job_does_not_claim_a_half_open_probe() {
        let a = target("a");
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![a.clone()]).await;
        let key = half_open(fixture.database(), &a).await;
        let plan = resolve_execution_plan("worker", &fixture.config, "balanced").unwrap();

        let (selected, rejected) = fixture
            .ctx
            .executor
            .pool
            .select_target(&ids(&["a"]), &plan, "")
            .await
            .unwrap();

        assert!(selected.is_none());
        assert_eq!(rejected, 1);
        assert_eq!(probe_owner(fixture.database(), &key).await, "");
    }

    #[tokio::test]
    async fn entering_capacity_counts_the_attempt_until_the_guard_drops() {
        let mut a = target("a");
        a.max_concurrency = 1;
        let fixture = Fixture::new(ScriptedDrivers::of(vec![]), vec![a.clone()]).await;
        let pool = &fixture.ctx.executor.pool;

        let guard = pool.enter_capacity(&a, &CancelToken::new()).await.unwrap();
        assert_eq!(pool.target_active("a"), 1);
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(pool.enter_capacity(&a, &cancel).await.is_none());
        assert_eq!(pool.target_active("a"), 1);

        drop(guard);
        assert_eq!(pool.target_active("a"), 0);
        assert!(lock(&pool.state).target_semaphores.is_empty());
    }
}
