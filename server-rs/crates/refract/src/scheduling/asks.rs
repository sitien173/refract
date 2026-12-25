//! The Coordinator ask registry. Per-job tokens stay in memory.
//! Question and answer state lives in the database.
//!
//! A cancelled `ask` call cannot leave an open question behind: the work runs in its own task, and that task
//! expires the question when the caller drops its future.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::oneshot;

use crate::models::{ActionResult, ApiError, ErrorCode, LIST_JOB_ID_ACTION, UNKNOWN_JOB_MESSAGE};
use crate::runner::attempts::AskRegistry as AttemptAskRegistry;
use crate::scheduling::hub::Hub;
use crate::store::{Database, StoreError, int_of, py_strip, text_of};

pub const NO_ANSWER_TEXT: &str =
    "No answer from coordinator; use your best judgment or end with BLOCKED.";
pub const MAX_ANSWER_LENGTH: usize = 8192;

/// The clock of the registry, in seconds. It is monotonic.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The monotonic clock in seconds since the first call.
pub fn monotonic_clock() -> Clock {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_secs_f64())
}

/// A failure of an ask registry operation.
#[derive(Debug)]
pub enum AskError {
    /// `AskAuthError`: the token is unknown, revoked, or bound to another job.
    Auth(String),
    /// `AskConflictError`: a question is already pending for the job.
    Conflict(String),
    /// The `ValueError` of Python: the argument is not valid.
    Invalid(String),
    /// The store failed.
    Store(StoreError),
}

impl fmt::Display for AskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AskError::Auth(message) | AskError::Conflict(message) | AskError::Invalid(message) => {
                f.write_str(message)
            }
            AskError::Store(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AskError {}

impl From<StoreError> for AskError {
    fn from(error: StoreError) -> Self {
        AskError::Store(error)
    }
}

/// The open question of a job.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingQuestion {
    pub question_id: String,
    pub text: String,
    /// Seconds until the question expires, or `None` when this registry holds no deadline for it.
    pub expires_in_s: Option<f64>,
}

struct Token {
    value: String,
    deadline: Mutex<Option<f64>>,
    attempt_id: Option<i64>,
    /// Above 0 for a host token: each use moves the deadline to now plus `lease_s`.
    lease_s: f64,
    /// The session transcript of a host job. Its sub-agent transcripts also renew the lease. It stays in memory.
    transcript: OnceLock<PathBuf>,
    /// The deadlines for which the transcripts were read: before the end, and at the end.
    checked: Mutex<(Option<f64>, Option<f64>)>,
}

/// How long before its end a lease reads the transcripts, at most.
const LEASE_CHECK_MARGIN_S: f64 = 5.0;

/// A lease whose transcripts are due for a read.
pub struct LeaseCheck {
    job_id: String,
    bound: Arc<Token>,
    pub transcript: PathBuf,
}

impl Token {
    fn deadline(&self) -> Option<f64> {
        *self
            .deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_deadline(&self, value: Option<f64>) {
        *self
            .deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn secure_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

/// 32 random bytes as URL-safe base64 without padding, like `secrets.token_urlsafe(32)`.
fn token_urlsafe() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    let mut text = String::with_capacity(43);
    for chunk in bytes.chunks(3) {
        let mut group = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            group |= u32::from(*byte) << (16 - 8 * index);
        }
        for index in 0..=chunk.len() {
            text.push(ALPHABET[((group >> (18 - 6 * index)) & 63) as usize] as char);
        }
    }
    text
}

/// Thread-safe registry of per-job tokens. Questions and answers live in the `questions` table.
pub struct AskRegistry {
    database: Arc<Database>,
    hub: Arc<Hub>,
    clock: Clock,
    /// Guards only the token map. It is never held across an await.
    tokens: Mutex<HashMap<String, Arc<Token>>>,
    /// The deadline and the issuing token of each open question ID. It is never held across an await.
    deadlines: Mutex<HashMap<i64, (f64, Arc<Token>)>>,
    /// Registration, answer acceptance, and expiry serialize here. It is held across database work.
    accept: tokio::sync::Mutex<()>,
}

impl AskRegistry {
    pub fn new(database: Arc<Database>, hub: Arc<Hub>) -> Arc<Self> {
        Self::with_clock(database, hub, monotonic_clock())
    }

    pub fn with_clock(database: Arc<Database>, hub: Arc<Hub>, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            database,
            hub,
            clock,
            tokens: Mutex::new(HashMap::new()),
            deadlines: Mutex::new(HashMap::new()),
            accept: tokio::sync::Mutex::new(()),
        })
    }

    /// Issue a fresh token bound to `job_id`, its attempt, and its optional agent deadline.
    ///
    /// A positive `lease_s` makes a host token: its deadline is the start plus the lease, and each use renews it.
    /// `started_at` is on the clock of this registry. It defaults to now.
    pub fn issue_token_with(
        &self,
        job_id: &str,
        agent_timeout_s: f64,
        started_at: Option<f64>,
        attempt_id: Option<i64>,
        lease_s: f64,
    ) -> String {
        let value = token_urlsafe();
        let base = started_at.unwrap_or_else(|| (self.clock)());
        let deadline = if lease_s > 0.0 {
            Some(base + lease_s)
        } else if agent_timeout_s > 0.0 {
            Some(base + agent_timeout_s)
        } else {
            None
        };
        locked(&self.tokens).insert(
            job_id.to_owned(),
            Arc::new(Token {
                value: value.clone(),
                deadline: Mutex::new(deadline),
                attempt_id,
                lease_s: lease_s.max(0.0),
                transcript: OnceLock::new(),
                checked: Mutex::new((None, None)),
            }),
        );
        value
    }

    /// Let the sub-agent transcripts of the session transcript `path` renew the lease of the job.
    pub fn watch_transcript(&self, job_id: &str, path: PathBuf) {
        if let Some(bound) = locked(&self.tokens).get(job_id) {
            let _ = bound.transcript.set(path);
        }
    }

    /// The leases whose transcripts are due for a read: once shortly before the end, and once at the end.
    pub fn lease_checks(&self) -> Vec<LeaseCheck> {
        let now = (self.clock)();
        let mut due = Vec::new();
        for (job_id, bound) in locked(&self.tokens).iter() {
            let (Some(transcript), Some(deadline)) = (bound.transcript.get(), bound.deadline())
            else {
                continue;
            };
            if now < deadline - (bound.lease_s / 4.0).min(LEASE_CHECK_MARGIN_S) {
                continue;
            }
            let mut checked = locked(&bound.checked);
            let slot = if now >= deadline {
                &mut checked.1
            } else {
                &mut checked.0
            };
            if *slot == Some(deadline) {
                continue;
            }
            *slot = Some(deadline);
            due.push(LeaseCheck {
                job_id: job_id.clone(),
                bound: bound.clone(),
                transcript: transcript.clone(),
            });
        }
        due
    }

    /// Move the deadline to the lease after an activity that was `age_s` seconds ago. It never moves back.
    pub fn renew_from_activity(&self, check: &LeaseCheck, age_s: f64) {
        if !self.token_is(&check.job_id, &check.bound) {
            return;
        }
        let renewed = (self.clock)() - age_s.max(0.0) + check.bound.lease_s;
        if check
            .bound
            .deadline()
            .is_some_and(|deadline| renewed > deadline)
        {
            check.bound.set_deadline(Some(renewed));
        }
    }

    /// The jobs whose host token lease has run out and that the runtime has not closed yet. A lease with a transcript
    /// ends only after [`AskRegistry::lease_checks`] has read it at this end.
    pub fn expired_jobs(&self) -> Vec<String> {
        let now = (self.clock)();
        locked(&self.tokens)
            .iter()
            .filter(|(_, bound)| {
                bound.lease_s > 0.0
                    && bound.deadline().is_some_and(|deadline| {
                        now >= deadline
                            && (bound.transcript.get().is_none()
                                || locked(&bound.checked).1 == Some(deadline))
                    })
            })
            .map(|(job_id, _)| job_id.clone())
            .collect()
    }

    /// Revoke the active token of `job_id` and wake its pending ask, which then expires its question.
    pub fn revoke_token(&self, job_id: &str) {
        locked(&self.tokens).remove(job_id);
        self.hub.wake(Some(job_id));
    }

    fn validate_locked(
        &self,
        tokens: &HashMap<String, Arc<Token>>,
        token: &str,
        job_id: Option<&str>,
    ) -> Result<(String, Arc<Token>), AskError> {
        if token.is_empty() {
            return Err(AskError::Auth("Token is empty".to_owned()));
        }
        let matched = tokens
            .iter()
            .find(|(_, bound)| secure_eq(bound.value.as_bytes(), token.as_bytes()))
            .map(|(id, bound)| (id.clone(), bound.clone()));
        let Some((matched_job_id, bound)) = matched else {
            return Err(AskError::Auth("Token is unknown".to_owned()));
        };
        if let Some(job_id) = job_id
            && !secure_eq(matched_job_id.as_bytes(), job_id.as_bytes())
        {
            return Err(AskError::Auth(format!(
                "Token belongs to job {matched_job_id}, not {job_id}"
            )));
        }
        if bound.lease_s > 0.0 {
            let now = (self.clock)();
            if bound.deadline().is_some_and(|deadline| now >= deadline) {
                return Err(AskError::Auth("Token lease expired".to_owned()));
            }
            bound.set_deadline(Some(now + bound.lease_s));
        }
        Ok((matched_job_id, bound))
    }

    /// Validate `token` against the active tokens and the optional `job_id`. Return the job ID of the token.
    pub fn validate_token(&self, token: &str, job_id: Option<&str>) -> Result<String, AskError> {
        let tokens = locked(&self.tokens);
        self.validate_locked(&tokens, token, job_id)
            .map(|(job_id, _)| job_id)
    }

    fn token_is(&self, job_id: &str, bound: &Arc<Token>) -> bool {
        locked(&self.tokens)
            .get(job_id)
            .is_some_and(|current| Arc::ptr_eq(current, bound))
    }

    /// Whether the job has an open question.
    pub async fn has_pending(&self, job_id: &str) -> Result<bool, StoreError> {
        Ok(self.database.open_question(job_id).await?.is_some())
    }

    /// The open question of the job, read from the database.
    pub async fn get_pending(&self, job_id: &str) -> Result<Option<PendingQuestion>, StoreError> {
        let Some(row) = self.database.open_question(job_id).await? else {
            return Ok(None);
        };
        let id = int_of(&row, "id").unwrap_or_default();
        let entry = locked(&self.deadlines)
            .get(&id)
            .map(|(deadline, _)| *deadline);
        // Rounded to milliseconds: float noise must not report more time than the timeout gave.
        let expires_in_s = entry
            .map(|deadline| (((deadline - (self.clock)()).max(0.0)) * 1000.0).round() / 1000.0);
        Ok(Some(PendingQuestion {
            question_id: id.to_string(),
            text: text_of(&row, "text").to_owned(),
            expires_in_s,
        }))
    }

    /// Persist an open question, then wait for its answer, a timeout, or cancellation.
    ///
    /// The wait is a hub subscription that reads the question row again on every wake-up.
    pub async fn ask(
        self: &Arc<Self>,
        token: &str,
        question: &str,
        timeout_s: f64,
        job_id: Option<&str>,
    ) -> Result<String, AskError> {
        let cleaned = py_strip(question);
        if cleaned.is_empty() {
            return Err(AskError::Invalid(
                "question must be a non-empty string".to_owned(),
            ));
        }
        let (resolved, bound, text, deadline, now) = {
            let tokens = locked(&self.tokens);
            let (resolved, bound) = self.validate_locked(&tokens, token, job_id)?;
            let text = cleaned.replace(token, "[redacted]");
            let now = (self.clock)();
            let mut deadline = now + timeout_s;
            if let Some(bound_deadline) = bound.deadline() {
                deadline = deadline.min(bound_deadline);
            }
            (resolved, bound, text, deadline, now)
        };
        if deadline <= now {
            return Ok(NO_ANSWER_TEXT.to_owned());
        }
        let (sender, receiver) = oneshot::channel();
        let registry = self.clone();
        tokio::spawn(async move {
            registry
                .ask_task(resolved, bound, text, deadline, sender)
                .await;
        });
        receiver.await.unwrap_or_else(|_| {
            Err(AskError::Invalid(
                "The ask task ended without a result".to_owned(),
            ))
        })
    }

    async fn ask_task(
        self: Arc<Self>,
        job_id: String,
        bound: Arc<Token>,
        text: String,
        deadline: f64,
        mut sender: oneshot::Sender<Result<String, AskError>>,
    ) {
        let subscription = self.hub.subscribe([job_id.clone()]);
        let question_id = match self.register(&job_id, &bound, &text, deadline).await {
            Ok(Some(id)) => id,
            Ok(None) => {
                let _ = sender.send(Err(AskError::Conflict(format!(
                    "A question is already pending for job {job_id}"
                ))));
                return;
            }
            Err(error) => {
                let _ = sender.send(Err(error));
                return;
            }
        };
        self.hub.publish(&job_id, "question");
        let outcome = tokio::select! {
            biased;
            () = sender.closed() => None,
            answer = self.await_answer(&subscription, question_id, &job_id, &bound, deadline) => Some(answer),
        };
        match outcome {
            Some(Ok(answer)) => {
                let _ = sender.send(Ok(answer.unwrap_or_else(|| NO_ANSWER_TEXT.to_owned())));
            }
            Some(Err(error)) => {
                let _ = self.expire(question_id).await;
                let _ = sender.send(Err(error));
            }
            None => {
                let _ = self.expire(question_id).await;
            }
        }
    }

    /// Persist `steps` on the running attempt of the token and publish `steps` when they changed.
    pub async fn update_steps(&self, token: &str, steps: Value) -> Result<bool, AskError> {
        let (job_id, bound) = {
            let tokens = locked(&self.tokens);
            self.validate_locked(&tokens, token, None)?
        };
        let Some(attempt_id) = bound.attempt_id else {
            return Err(AskError::Auth(
                "Token is not bound to a running attempt".to_owned(),
            ));
        };
        if !self.token_is(&job_id, &bound) {
            return Err(AskError::Auth("Token was revoked".to_owned()));
        }
        let changed = match self.database.update_attempt_steps(attempt_id, steps).await {
            Ok(changed) => changed,
            Err(StoreError::AttemptNotRunning(_)) => {
                return Err(AskError::Auth(format!(
                    "Attempt {attempt_id} is not running"
                )));
            }
            Err(error) => return Err(error.into()),
        };
        if changed {
            self.hub.publish(&job_id, "steps");
        }
        Ok(changed)
    }

    /// Insert the open question while `bound` is still the token of the job and the job still runs.
    ///
    /// A revocation only takes the token lock, so the token is checked again after the insert. A revocation that
    /// lands in between expires the row here, before this call returns. So no question stays registered under a
    /// revoked token, and `deliver_answer` cannot accept one in the gap.
    async fn register(
        &self,
        job_id: &str,
        bound: &Arc<Token>,
        text: &str,
        deadline: f64,
    ) -> Result<Option<i64>, AskError> {
        let _accept = self.accept.lock().await;
        if !self.token_is(job_id, bound) {
            return Err(AskError::Auth("Token was revoked".to_owned()));
        }
        let question_id = match self.database.ask_question(job_id, text).await {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(None),
            Err(StoreError::JobNotRunning(_)) => {
                return Err(AskError::Auth(format!("Job {job_id} is not running")));
            }
            Err(error) => return Err(error.into()),
        };
        self.publish_board(job_id).await;
        locked(&self.deadlines).insert(question_id, (deadline, bound.clone()));
        if !self.token_is(job_id, bound) {
            self.expire_locked(question_id).await?;
            return Err(AskError::Auth("Token was revoked".to_owned()));
        }
        Ok(Some(question_id))
    }

    /// Expire by compare-and-set, then drop the deadline. The caller holds the accept lock.
    async fn expire_locked(&self, question_id: i64) -> Result<bool, StoreError> {
        let expired = self.database.expire_question(question_id).await;
        locked(&self.deadlines).remove(&question_id);
        expired
    }

    async fn expire(&self, question_id: i64) -> Result<bool, StoreError> {
        let _accept = self.accept.lock().await;
        self.expire_locked(question_id).await
    }

    async fn await_answer(
        &self,
        subscription: &crate::scheduling::hub::Subscription,
        question_id: i64,
        job_id: &str,
        bound: &Arc<Token>,
        deadline: f64,
    ) -> Result<Option<String>, AskError> {
        loop {
            subscription.clear();
            let row = self.database.question(question_id).await?;
            let state = row.as_ref().map_or("", |row| text_of(row, "state"));
            if let (Some(row), "answered") = (&row, state) {
                return Ok(Some(text_of(row, "answer").to_owned()));
            }
            let revoked = !self.token_is(job_id, bound);
            let remaining = deadline - (self.clock)();
            if row.is_none() || state == "expired" {
                return Ok(None);
            }
            if revoked || remaining <= 0.0 {
                if self.expire(question_id).await? {
                    return Ok(None);
                }
                // An answer won the race against the expiry. Read it on the next pass.
                continue;
            }
            subscription
                .wait(Some(Duration::from_secs_f64(remaining)))
                .await;
        }
    }

    /// Publish `board` after a commit that added a post. A job without a board added none.
    async fn publish_board(&self, job_id: &str) {
        if let Ok(Some(record)) = self.database.job_record(job_id).await
            && record.get("board_id").is_some_and(|board| !board.is_null())
        {
            self.hub.publish("", "board");
        }
    }

    /// Answer the open question of the job by compare-and-set and publish `answer`.
    ///
    /// Return false when no question is open, the ID differs from `expected_question_id`, the token of the
    /// question was revoked, its deadline passed, or a concurrent answer won. The token is checked under the accept
    /// lock, so a revocation that returns before this check always rejects the answer. That check is the
    /// linearization point: an answer whose check passed before `revoke_token` removed the token overlaps that
    /// revocation and can be ordered before it. `revoke_token` never waits for this lock or its database write, and
    /// the compare-and-set of the question row prevents a second outcome. The `answer` post of a board job commits
    /// with that compare-and-set and carries `author_kind`.
    pub async fn deliver_answer(
        &self,
        job_id: &str,
        answer: &str,
        expected_question_id: Option<&str>,
        author_kind: &str,
    ) -> Result<bool, StoreError> {
        {
            let _accept = self.accept.lock().await;
            let Some(row) = self.database.open_question(job_id).await? else {
                return Ok(false);
            };
            let id = int_of(&row, "id").unwrap_or_default();
            if expected_question_id.is_some_and(|expected| id.to_string() != expected) {
                return Ok(false);
            }
            let entry = locked(&self.deadlines).get(&id).cloned();
            if let Some((deadline, issuer)) = entry
                && (!self.token_is(job_id, &issuer) || (self.clock)() >= deadline)
            {
                // The token was revoked or the deadline passed before this answer arrived. Expire here, so the
                // answer cannot win.
                self.expire_locked(id).await?;
                self.hub.wake(Some(job_id));
                return Ok(false);
            }
            if !self
                .database
                .answer_question(id, answer, author_kind)
                .await?
            {
                return Ok(false);
            }
            locked(&self.deadlines).remove(&id);
        }
        self.hub.publish(job_id, "answer");
        self.publish_board(job_id).await;
        Ok(true)
    }
}

impl AttemptAskRegistry for AskRegistry {
    /// The attempt loop passes `started_at` on its own monotonic clock. The registry takes its own clock at the
    /// call, which the attempt loop makes right after it reads that clock.
    fn issue_token(
        &self,
        job_id: &str,
        agent_timeout_s: u64,
        _started_at: f64,
        attempt_id: Option<i64>,
    ) -> String {
        self.issue_token_with(job_id, agent_timeout_s as f64, None, attempt_id, 0.0)
    }

    fn revoke_token(&self, job_id: &str) {
        AskRegistry::revoke_token(self, job_id);
    }
}

/// Deliver an answer to the open question of the job. `author_kind` names who wrote it on the board.
pub async fn answer_job(
    database: &Database,
    asks: &AskRegistry,
    job_id: &str,
    answer: &str,
    expected_question_id: Option<&str>,
    author_kind: &str,
) -> Result<ActionResult, ApiError> {
    let job = database
        .job(job_id)
        .await
        .map_err(crate::runner::api_error)?
        .ok_or_else(|| {
            ApiError::new(ErrorCode::UnknownJob, UNKNOWN_JOB_MESSAGE)
                .with_next_action(LIST_JOB_ID_ACTION)
        })?;
    if job.state.is_terminal() {
        return Err(ApiError::new(
            ErrorCode::InvalidState,
            format!("Job {job_id} is in terminal state '{}'.", job.state),
        )
        .with_next_action("Inspect using wait; use a new job if appropriate."));
    }
    if answer.is_empty() {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "Answer must be a non-empty string.",
        )
        .with_next_action("Provide a non-empty answer string."));
    }
    if answer.chars().count() > MAX_ANSWER_LENGTH {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!("Answer exceeds maximum length of {MAX_ANSWER_LENGTH} characters."),
        )
        .with_next_action(format!(
            "Provide an answer up to {MAX_ANSWER_LENGTH} characters."
        )));
    }
    let delivered = asks
        .deliver_answer(job_id, answer, expected_question_id, author_kind)
        .await
        .map_err(crate::runner::api_error)?;
    if !delivered {
        return Err(ApiError::new(
            ErrorCode::InvalidState,
            format!("No question is pending for job {job_id}, or it expired."),
        )
        .with_next_action("Inspect using wait; use a new job if appropriate."));
    }
    Ok(ActionResult {
        success: true,
        job_id: job_id.to_owned(),
        state: job.state,
        error: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use crate::models::JobState;
    use crate::store::testing::{add_job, db_with_project};

    use super::*;

    struct Fixture {
        registry: Arc<AskRegistry>,
        database: Arc<Database>,
        hub: Arc<Hub>,
        _dir: tempfile::TempDir,
    }

    async fn make(job_ids: &[&str]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let database = Arc::new(db_with_project(&dir).await);
        for job_id in job_ids {
            add_job(&database, job_id).await;
            database.start_job(job_id).await.unwrap();
        }
        let hub = Hub::new();
        Fixture {
            registry: AskRegistry::new(database.clone(), hub.clone()),
            database,
            hub,
            _dir: dir,
        }
    }

    async fn states(database: &Database, job_id: &str) -> Vec<String> {
        let job_id = job_id.to_owned();
        database
            .read(move |conn| {
                let mut statement =
                    conn.prepare("SELECT state FROM questions WHERE job_id = ? ORDER BY id")?;
                statement.query_map([job_id], |row| row.get(0))?.collect()
            })
            .await
            .unwrap()
    }

    /// Wait on a hub subscription for the open question row of the job.
    ///
    /// The row is visible in the database before `register` stores the deadline and checks the token again. Register
    /// holds the accept lock for that whole span. So after the row appears, take the lock once and read the question
    /// again: the caller then sees a fully registered question, as `deliver_answer` does.
    async fn wait_open(fixture: &Fixture, job_id: &str) -> PendingQuestion {
        let subscription = fixture.hub.subscribe([job_id]);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                subscription.clear();
                if fixture
                    .registry
                    .get_pending(job_id)
                    .await
                    .unwrap()
                    .is_some()
                {
                    drop(fixture.registry.accept.lock().await);
                    if let Some(pending) = fixture.registry.get_pending(job_id).await.unwrap() {
                        return pending;
                    }
                }
                subscription.wait(Some(Duration::from_secs(2))).await;
            }
        })
        .await
        .expect("an open question")
    }

    fn spawn_ask(
        fixture: &Fixture,
        token: &str,
        question: &str,
        timeout_s: f64,
    ) -> tokio::task::JoinHandle<Result<String, AskError>> {
        let (registry, token, question) = (
            fixture.registry.clone(),
            token.to_owned(),
            question.to_owned(),
        );
        tokio::spawn(async move { registry.ask(&token, &question, timeout_s, None).await })
    }

    fn deliver(
        fixture: &Fixture,
        job_id: &str,
        answer: &str,
    ) -> impl std::future::Future<Output = bool> {
        let (registry, job_id, answer) = (
            fixture.registry.clone(),
            job_id.to_owned(),
            answer.to_owned(),
        );
        async move {
            registry
                .deliver_answer(&job_id, &answer, None, "coordinator")
                .await
                .unwrap()
        }
    }

    fn issue(registry: &AskRegistry, job_id: &str) -> String {
        registry.issue_token_with(job_id, 0.0, None, None, 0.0)
    }

    #[tokio::test]
    async fn issue_token_and_validate() {
        let fixture = make(&[]).await;
        let token = issue(&fixture.registry, "job-123");
        assert_eq!(token.len(), 43);
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_eq!(
            fixture.registry.validate_token(&token, None).unwrap(),
            "job-123"
        );
        assert_eq!(
            fixture
                .registry
                .validate_token(&token, Some("job-123"))
                .unwrap(),
            "job-123"
        );
        let wrong = fixture
            .registry
            .validate_token(&token, Some("job-456"))
            .unwrap_err();
        assert_eq!(
            wrong.to_string(),
            "Token belongs to job job-123, not job-456"
        );
        assert_eq!(
            fixture
                .registry
                .validate_token("unknown-token", None)
                .unwrap_err()
                .to_string(),
            "Token is unknown"
        );
        assert_eq!(
            fixture
                .registry
                .validate_token("", None)
                .unwrap_err()
                .to_string(),
            "Token is empty"
        );
        assert_ne!(token, issue(&fixture.registry, "job-456"));
    }

    #[tokio::test]
    async fn revoke_token() {
        let fixture = make(&[]).await;
        let token = issue(&fixture.registry, "job-123");
        fixture.registry.revoke_token("job-123");
        assert!(matches!(
            fixture.registry.validate_token(&token, None),
            Err(AskError::Auth(_))
        ));
    }

    #[tokio::test]
    async fn ask_writes_an_open_row_and_publishes_question_and_answer() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let subscription = fixture.hub.subscribe(["job-1"]);
        let task = spawn_ask(&fixture, &token, "How do I fix this?", 2.0);
        let pending = wait_open(&fixture, "job-1").await;
        assert_eq!(pending.text, "How do I fix this?");
        assert_eq!(states(&fixture.database, "job-1").await, ["open"]);
        assert!(deliver(&fixture, "job-1", "This is the coordinator answer").await);
        assert_eq!(
            task.await.unwrap().unwrap(),
            "This is the coordinator answer"
        );
        let kinds: Vec<String> = subscription
            .drain()
            .into_iter()
            .map(|(_, kind)| kind)
            .collect();
        assert_eq!(kinds[0], "question");
        assert!(kinds.contains(&"answer".to_owned()));
        assert_eq!(states(&fixture.database, "job-1").await, ["answered"]);
        assert!(!fixture.registry.has_pending("job-1").await.unwrap());
    }

    #[tokio::test]
    async fn a_concurrent_second_answer_returns_false() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let task = spawn_ask(&fixture, &token, "Pick", 2.0);
        wait_open(&fixture, "job-1").await;
        let first = deliver(&fixture, "job-1", "first").await;
        let second = deliver(&fixture, "job-1", "second").await;
        assert_eq!((first, second), (true, false));
        assert_eq!(task.await.unwrap().unwrap(), "first");
    }

    #[tokio::test]
    async fn ask_conflicts_when_a_question_is_already_pending() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let first = spawn_ask(&fixture, &token, "Question 1", 2.0);
        wait_open(&fixture, "job-1").await;
        let second = fixture.registry.ask(&token, "Question 2", 1.0, None).await;
        assert!(matches!(second, Err(AskError::Conflict(_))), "{second:?}");
        deliver(&fixture, "job-1", "Done").await;
        first.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn ask_timeout_marks_the_row_expired() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let answer = fixture
            .registry
            .ask(&token, "Will this time out?", 0.05, None)
            .await;
        assert_eq!(answer.unwrap(), NO_ANSWER_TEXT);
        assert_eq!(states(&fixture.database, "job-1").await, ["expired"]);
        assert!(!fixture.registry.has_pending("job-1").await.unwrap());
    }

    #[tokio::test]
    async fn ask_timeout_is_bounded_by_the_workflow_deadline() {
        let fixture = make(&["job-deadline"]).await;
        let token = fixture
            .registry
            .issue_token_with("job-deadline", 0.15, None, None, 0.0);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let started = Instant::now();
        let answer = fixture
            .registry
            .ask(&token, "Late question", 2.0, None)
            .await;
        assert_eq!(answer.unwrap(), NO_ANSWER_TEXT);
        // Far below the 2 s timeout, so scheduler noise cannot fail it. The workflow deadline is 0.15 s.
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!fixture.registry.has_pending("job-deadline").await.unwrap());
    }

    #[tokio::test]
    async fn ask_timeout_keeps_an_unlimited_workflow_and_the_configured_cap() {
        let fixture = make(&["job-normal", "job-unlimited", "job-short"]).await;
        let normal = fixture
            .registry
            .issue_token_with("job-normal", 1.0, None, None, 0.0);
        let task = spawn_ask(&fixture, &normal, "Normal question", 0.5);
        wait_open(&fixture, "job-normal").await;
        deliver(&fixture, "job-normal", "normal answer").await;
        assert_eq!(task.await.unwrap().unwrap(), "normal answer");
        let unlimited = fixture
            .registry
            .issue_token_with("job-unlimited", 0.0, None, None, 0.0);
        let task = spawn_ask(&fixture, &unlimited, "Question", 0.5);
        wait_open(&fixture, "job-unlimited").await;
        deliver(&fixture, "job-unlimited", "answered").await;
        assert_eq!(task.await.unwrap().unwrap(), "answered");
        let short = fixture
            .registry
            .issue_token_with("job-short", 0.03, None, None, 0.0);
        let started = Instant::now();
        let answer = fixture
            .registry
            .ask(&short, "Short workflow", 1.0, None)
            .await;
        assert_eq!(answer.unwrap(), NO_ANSWER_TEXT);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn revoking_the_token_releases_the_ask_with_the_no_answer_text() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let task = spawn_ask(&fixture, &token, "Waiting for answer...", 2.0);
        wait_open(&fixture, "job-1").await;
        fixture.registry.revoke_token("job-1");
        assert_eq!(task.await.unwrap().unwrap(), NO_ANSWER_TEXT);
        assert_eq!(states(&fixture.database, "job-1").await, ["expired"]);
    }

    #[tokio::test]
    async fn a_dropped_ask_expires_the_row_and_removes_the_subscriber() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let task = spawn_ask(&fixture, &token, "Question", 5.0);
        wait_open(&fixture, "job-1").await;
        task.abort();
        let _ = task.await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while states(&fixture.database, "job-1").await != ["expired"]
                || fixture.hub.subscriber_count() != 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the question expires and the subscriber is gone");
    }

    #[tokio::test]
    async fn an_answer_after_the_question_deadline_is_rejected() {
        let fixture = make(&["job-late"]).await;
        let token = issue(&fixture.registry, "job-late");
        let answer = fixture
            .registry
            .ask(&token, "Still there?", 0.05, None)
            .await;
        assert_eq!(answer.unwrap(), NO_ANSWER_TEXT);
        assert!(!deliver(&fixture, "job-late", "too late").await);
        assert_eq!(states(&fixture.database, "job-late").await, ["expired"]);
    }

    #[tokio::test]
    async fn the_deadline_check_rejects_an_answer_that_races_the_timeout() {
        let fixture = make(&["job-race"]).await;
        let token = issue(&fixture.registry, "job-race");
        let task = spawn_ask(&fixture, &token, "Question", 0.2);
        wait_open(&fixture, "job-race").await;
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert!(!deliver(&fixture, "job-race", "late").await);
        assert_eq!(task.await.unwrap().unwrap(), NO_ANSWER_TEXT);
    }

    #[tokio::test]
    async fn revoked_tokens_are_not_retained() {
        let fixture = make(&[]).await;
        let mut tokens: Vec<String> = (0..20)
            .map(|index| {
                fixture
                    .registry
                    .issue_token_with(&format!("job-{index}"), 60.0, None, None, 0.0)
            })
            .collect();
        tokens.push(issue(&fixture.registry, "job-0"));
        for index in 0..20 {
            fixture.registry.revoke_token(&format!("job-{index}"));
        }
        assert_eq!(locked(&fixture.registry.tokens).len(), 0);
        for token in tokens {
            let error = fixture.registry.validate_token(&token, None).unwrap_err();
            assert!(error.to_string().contains("unknown"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_blank_question_is_rejected_before_the_token_is_checked() {
        let fixture = make(&[]).await;
        for question in ["", "   "] {
            let error = fixture
                .registry
                .ask("unknown-token", question, 1.0, None)
                .await
                .unwrap_err();
            assert!(
                matches!(&error, AskError::Invalid(text) if text == "question must be a non-empty string")
            );
        }
    }

    #[tokio::test]
    async fn ask_with_no_time_left_writes_no_row() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let answer = fixture.registry.ask(&token, "Question", 0.0, None).await;
        assert_eq!(answer.unwrap(), NO_ANSWER_TEXT);
        assert!(states(&fixture.database, "job-1").await.is_empty());
    }

    #[tokio::test]
    async fn the_pending_question_reports_seconds_until_it_expires() {
        let fixture = make(&["job-exp"]).await;
        let token = issue(&fixture.registry, "job-exp");
        let task = spawn_ask(&fixture, &token, "Which path?", 120.0);
        let pending = wait_open(&fixture, "job-exp").await;
        let left = pending.expires_in_s.expect("a deadline");
        assert!(left > 0.0 && left <= 120.0, "{left}");
        assert!(deliver(&fixture, "job-exp", "left").await);
        assert_eq!(task.await.unwrap().unwrap(), "left");
        assert_eq!(fixture.registry.get_pending("job-exp").await.unwrap(), None);
    }

    #[tokio::test]
    async fn deliver_answer_checks_the_expected_question_id() {
        let fixture = make(&["job-qid-test"]).await;
        let token = issue(&fixture.registry, "job-qid-test");
        let task = spawn_ask(&fixture, &token, "Question with ID", 2.0);
        let pending = wait_open(&fixture, "job-qid-test").await;
        let wrong = fixture
            .registry
            .deliver_answer(
                "job-qid-test",
                "Wrong answer",
                Some("wrong-qid"),
                "coordinator",
            )
            .await
            .unwrap();
        assert!(!wrong);
        assert!(fixture.registry.has_pending("job-qid-test").await.unwrap());
        let right = fixture
            .registry
            .deliver_answer(
                "job-qid-test",
                "Right answer",
                Some(&pending.question_id),
                "coordinator",
            )
            .await
            .unwrap();
        assert!(right);
        assert!(!fixture.registry.has_pending("job-qid-test").await.unwrap());
        assert_eq!(task.await.unwrap().unwrap(), "Right answer");
    }

    #[tokio::test]
    async fn the_question_text_never_holds_the_token() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let task = spawn_ask(&fixture, &token, &format!("use {token} please"), 2.0);
        let pending = wait_open(&fixture, "job-1").await;
        assert_eq!(pending.text, "use [redacted] please");
        deliver(&fixture, "job-1", "ok").await;
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_host_token_lease_renews_on_use_and_expires() {
        // A manual clock: the lease steps must not depend on how late a loaded machine wakes a sleep.
        let millis = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock: Clock = {
            let millis = millis.clone();
            Arc::new(move || millis.load(std::sync::atomic::Ordering::SeqCst) as f64 / 1000.0)
        };
        let dir = tempfile::tempdir().unwrap();
        let database = Arc::new(db_with_project(&dir).await);
        let registry = AskRegistry::with_clock(database, Hub::new(), clock);
        let advance = |by: u64| {
            millis.fetch_add(by, std::sync::atomic::Ordering::SeqCst);
        };
        let token = registry.issue_token_with("host-1", 0.0, None, None, 0.08);
        assert!(registry.expired_jobs().is_empty());
        advance(50);
        assert!(registry.validate_token(&token, None).is_ok());
        advance(50);
        // The use renewed the lease, so it has not run out yet.
        assert!(registry.expired_jobs().is_empty());
        advance(80);
        assert_eq!(registry.expired_jobs(), ["host-1"]);
        let error = registry.validate_token(&token, None).unwrap_err();
        assert_eq!(error.to_string(), "Token lease expired");
    }

    #[tokio::test]
    async fn update_steps_needs_a_token_bound_to_a_running_attempt() {
        let fixture = make(&["job-s"]).await;
        let unbound = issue(&fixture.registry, "job-s");
        let error = fixture
            .registry
            .update_steps(&unbound, json_steps())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Token is not bound to a running attempt");
        let attempt_id = fixture
            .database
            .begin_attempt("job-s", "primary", "initial", "", Some(true), "")
            .await
            .unwrap()
            .expect("a running job gets an attempt");
        let bound = fixture
            .registry
            .issue_token_with("job-s", 0.0, None, Some(attempt_id), 0.0);
        assert!(
            fixture
                .registry
                .update_steps(&bound, json_steps())
                .await
                .unwrap()
        );
        assert!(
            !fixture
                .registry
                .update_steps(&bound, json_steps())
                .await
                .unwrap()
        );
        fixture.registry.revoke_token("job-s");
        assert!(
            fixture
                .registry
                .update_steps(&bound, json_steps())
                .await
                .is_err()
        );
    }

    fn json_steps() -> Value {
        serde_json::json!([{"title": "One", "status": "in_progress"}])
    }

    #[tokio::test]
    async fn answer_job_rules() {
        let fixture = make(&["job-a"]).await;
        let database = &fixture.database;
        let unknown = answer_job(
            database,
            &fixture.registry,
            "nope",
            "x",
            None,
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(unknown.code, ErrorCode::UnknownJob);
        let blank = answer_job(
            database,
            &fixture.registry,
            "job-a",
            "",
            None,
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(blank.code, ErrorCode::InvalidRequest);
        assert_eq!(blank.message, "Answer must be a non-empty string.");
        let long = "x".repeat(MAX_ANSWER_LENGTH + 1);
        let too_long = answer_job(
            database,
            &fixture.registry,
            "job-a",
            &long,
            None,
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(
            too_long.message,
            "Answer exceeds maximum length of 8192 characters."
        );
        let nothing = answer_job(
            database,
            &fixture.registry,
            "job-a",
            "ok",
            None,
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(nothing.code, ErrorCode::InvalidState);
        assert_eq!(
            nothing.message,
            "No question is pending for job job-a, or it expired."
        );
        let token = issue(&fixture.registry, "job-a");
        let task = spawn_ask(&fixture, &token, "Runtime question", 5.0);
        let pending = wait_open(&fixture, "job-a").await;
        let mismatch = answer_job(
            database,
            &fixture.registry,
            "job-a",
            "Bad answer",
            Some("wrong-id"),
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(mismatch.code, ErrorCode::InvalidState);
        assert!(fixture.registry.has_pending("job-a").await.unwrap());
        let done = answer_job(
            database,
            &fixture.registry,
            "job-a",
            "Good answer",
            Some(&pending.question_id),
            "coordinator",
        )
        .await
        .unwrap();
        assert!(done.success);
        assert_eq!(done.state, JobState::Running);
        assert_eq!(task.await.unwrap().unwrap(), "Good answer");
        database
            .finish_job(
                "job-a",
                "succeeded",
                crate::store::jobs::FinishJob::default(),
            )
            .await
            .unwrap();
        let terminal = answer_job(
            database,
            &fixture.registry,
            "job-a",
            "late",
            None,
            "coordinator",
        )
        .await
        .unwrap_err();
        assert_eq!(
            terminal.message,
            "Job job-a is in terminal state 'succeeded'."
        );
    }

    use crate::runtime::test_support::{eventually, park_writer};

    #[tokio::test]
    async fn a_revocation_while_the_registration_is_blocked_leaves_no_open_question() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let parked = park_writer(&fixture.database).await;
        let ask = spawn_ask(&fixture, &token, "q?", 5.0);
        // The insert of the question queues behind the parked write.
        tokio::time::sleep(Duration::from_millis(100)).await;
        fixture.registry.revoke_token("job-1");
        parked.release();
        assert!(matches!(ask.await.unwrap(), Err(AskError::Auth(_))));
        assert!(
            fixture
                .database
                .open_question("job-1")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(states(&fixture.database, "job-1").await, ["expired"]);
        assert!(locked(&fixture.registry.deadlines).is_empty());
    }

    #[tokio::test]
    async fn a_cancelled_ask_during_a_blocked_insert_leaves_no_open_question() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let parked = park_writer(&fixture.database).await;
        let ask = spawn_ask(&fixture, &token, "q?", 5.0);
        tokio::time::sleep(Duration::from_millis(100)).await;
        ask.abort();
        let _ = ask.await;
        parked.release();
        eventually(|| async { states(&fixture.database, "job-1").await == ["expired"] }).await;
        assert!(
            fixture
                .database
                .open_question("job-1")
                .await
                .unwrap()
                .is_none()
        );
        eventually(|| async { locked(&fixture.registry.deadlines).is_empty() }).await;
    }

    #[tokio::test]
    async fn an_ask_on_a_finished_job_registers_nothing() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        assert!(
            fixture
                .database
                .finish_job("job-1", "succeeded", Default::default())
                .await
                .unwrap()
        );
        let result = fixture.registry.ask(&token, "q?", 5.0, None).await;
        assert!(matches!(result, Err(AskError::Auth(_))), "{result:?}");
        assert!(states(&fixture.database, "job-1").await.is_empty());
    }

    #[tokio::test]
    async fn an_answer_after_the_revocation_is_rejected_before_the_ask_expires_its_question() {
        let fixture = make(&["job-1"]).await;
        let token = issue(&fixture.registry, "job-1");
        let ask = spawn_ask(&fixture, &token, "q?", 30.0);
        wait_open(&fixture, "job-1").await;
        fixture.registry.revoke_token("job-1");
        assert!(!deliver(&fixture, "job-1", "yes").await);
        eventually(|| async { states(&fixture.database, "job-1").await == ["expired"] }).await;
        assert_eq!(ask.await.unwrap().unwrap(), NO_ANSWER_TEXT);
    }
}
