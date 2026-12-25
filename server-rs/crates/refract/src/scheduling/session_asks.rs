//! Port of `server/src/refract/scheduling/session_asks.py`: the in-memory registry of the questions and the reply
//! requests of Claude Code sessions.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::Notify;

use crate::config::inspection::iso_utc;
use crate::scheduling::asks::{Clock, monotonic_clock};
use crate::scheduling::hub::Hub;

pub const MAX_ANSWER_LENGTH: usize = 8192;
pub const LEASE_S: f64 = 60.0;
pub const REPLY_DEADLINE_S: f64 = 3540.0;
pub const REPLY_NOTIFY_DELAY_S: f64 = 120.0;
/// Finished asks stay readable for a short time, so a late `get` still sees the final state.
pub const FINISHED_RETENTION_S: f64 = 300.0;
/// The latest input prompt ID of a session is kept this long after its last ask is gone.
pub const INPUT_PROMPT_RETENTION_S: f64 = 3600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionAskKind {
    Question,
    Reply,
    Permission,
}

impl SessionAskKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionAskKind::Question => "question",
            SessionAskKind::Reply => "reply",
            SessionAskKind::Permission => "permission",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionAskState {
    Open,
    Answered,
    Closed,
    Expired,
}

impl SessionAskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionAskState::Open => "open",
            SessionAskState::Answered => "answered",
            SessionAskState::Closed => "closed",
            SessionAskState::Expired => "expired",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerSource {
    Dashboard,
    Telegram,
}

impl AnswerSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            AnswerSource::Dashboard => "dashboard",
            AnswerSource::Telegram => "telegram",
        }
    }
}

/// A question or a reply request of a session. The registry returns copies of its state.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionAsk {
    pub id: String,
    pub kind: SessionAskKind,
    pub session_id: String,
    pub cwd: String,
    pub questions: Vec<Value>,
    pub message: String,
    pub created_at: f64,
    pub deadline: f64,
    pub lease_until: f64,
    pub state: SessionAskState,
    pub answers: IndexMap<String, String>,
    pub reply: String,
    pub source: Option<AnswerSource>,
    pub notified: bool,
    pub request_id: String,
    pub tool_name: String,
    pub description: String,
    pub input_preview: String,
    pub verdict: Option<String>,
}

/// A failure of a registry operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionAskError {
    /// The `KeyError` of Python: no ask has this ID.
    NotFound(String),
    /// `SessionAskClosed`: the ask is no longer open.
    Closed(String),
    /// `SessionAskInvalid`: the answer or the reply does not fit the ask.
    Invalid(String),
}

impl fmt::Display for SessionAskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionAskError::NotFound(text)
            | SessionAskError::Closed(text)
            | SessionAskError::Invalid(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for SessionAskError {}

/// Called with a copy of an ask after each state change.
pub type Listener = Arc<dyn Fn(&SessionAsk) + Send + Sync>;

#[derive(Default)]
struct Inner {
    asks: IndexMap<String, SessionAsk>,
    finished_at: HashMap<String, f64>,
    /// The latest input prompt ID of each session and when it was recorded, on the registry clock.
    input_prompt: HashMap<String, (String, f64)>,
    waiters: HashMap<String, Vec<(u64, Arc<Notify>)>>,
    listeners: Vec<Listener>,
}

impl Inner {
    fn require(&self, ask_id: &str) -> Result<&SessionAsk, SessionAskError> {
        self.asks
            .get(ask_id)
            .ok_or_else(|| SessionAskError::NotFound(ask_id.to_owned()))
    }

    fn require_open(&mut self, ask_id: &str) -> Result<&mut SessionAsk, SessionAskError> {
        match self.asks.get_mut(ask_id) {
            None => Err(SessionAskError::NotFound(ask_id.to_owned())),
            Some(ask) if ask.state != SessionAskState::Open => {
                Err(SessionAskError::Closed(ask_id.to_owned()))
            }
            Some(ask) => Ok(ask),
        }
    }

    fn finish(&mut self, ask_id: &str, state: SessionAskState, now: f64) {
        if let Some(ask) = self.asks.get_mut(ask_id) {
            ask.state = state;
            self.finished_at.insert(ask_id.to_owned(), now);
        }
    }
}

fn token_urlsafe_12() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).expect("the operating system provides random bytes");
    let mut text = String::with_capacity(16);
    for chunk in bytes.chunks(3) {
        let group = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        for index in 0..4 {
            text.push(ALPHABET[((group >> (18 - 6 * index)) & 63) as usize] as char);
        }
    }
    text
}

/// Thread-safe store of open session asks. The first answer wins.
///
/// One lock guards every state change. It is never held while a caller awaits, and listeners, waiters, and hub
/// signals run after it is released.
pub struct SessionAskRegistry {
    hub: Arc<Hub>,
    timeout_s: f64,
    clock: Clock,
    inner: Mutex<Inner>,
    next_waiter: AtomicU64,
}

/// Removes a waiter when its wait ends, also when the future is dropped.
struct WaiterGuard<'a> {
    registry: &'a SessionAskRegistry,
    ask_id: String,
    waiter_id: u64,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        let now = (self.registry.clock)();
        let mut inner = self.registry.inner();
        if let Some(waiters) = inner.waiters.get_mut(&self.ask_id) {
            waiters.retain(|(id, _)| *id != self.waiter_id);
            if waiters.is_empty() {
                inner.waiters.remove(&self.ask_id);
            }
        }
        if let Some(ask) = inner.asks.get_mut(&self.ask_id)
            && ask.state == SessionAskState::Open
        {
            ask.lease_until = now + LEASE_S;
        }
    }
}

impl SessionAskRegistry {
    pub fn new(hub: Arc<Hub>, timeout_s: u64) -> Arc<Self> {
        Self::with_clock(hub, timeout_s, monotonic_clock())
    }

    pub fn with_clock(hub: Arc<Hub>, timeout_s: u64, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            hub,
            timeout_s: timeout_s as f64,
            clock,
            inner: Mutex::new(Inner::default()),
            next_waiter: AtomicU64::new(0),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Store a new open ask. The caller holds the lock.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        inner: &mut Inner,
        kind: SessionAskKind,
        session_id: &str,
        cwd: &str,
        questions: Vec<Value>,
        message: &str,
        deadline_s: f64,
    ) -> String {
        let now = (self.clock)();
        let ask = SessionAsk {
            id: token_urlsafe_12(),
            kind,
            session_id: session_id.to_owned(),
            cwd: cwd.to_owned(),
            questions,
            message: message.to_owned(),
            created_at: now,
            deadline: now + deadline_s,
            lease_until: now + LEASE_S,
            state: SessionAskState::Open,
            answers: IndexMap::new(),
            reply: String::new(),
            source: None,
            notified: false,
            request_id: String::new(),
            tool_name: String::new(),
            description: String::new(),
            input_preview: String::new(),
            verdict: None,
        };
        let id = ask.id.clone();
        inner.asks.insert(id.clone(), ask);
        id
    }

    pub fn create_question(
        &self,
        session_id: &str,
        cwd: &str,
        questions: Vec<Value>,
    ) -> SessionAsk {
        let ask = {
            let mut inner = self.inner();
            let id = self.add(
                &mut inner,
                SessionAskKind::Question,
                session_id,
                cwd,
                questions,
                "",
                self.timeout_s,
            );
            inner.asks[&id].clone()
        };
        self.emit(&ask);
        ask
    }

    pub fn create_permission(
        &self,
        session_id: &str,
        cwd: &str,
        request_id: &str,
        tool_name: &str,
        description: &str,
        input_preview: &str,
    ) -> SessionAsk {
        let ask = {
            let mut inner = self.inner();
            let id = self.add(
                &mut inner,
                SessionAskKind::Permission,
                session_id,
                cwd,
                Vec::new(),
                "",
                self.timeout_s,
            );
            let ask = &mut inner.asks[&id];
            ask.request_id = request_id.to_owned();
            ask.tool_name = tool_name.to_owned();
            ask.description = description.to_owned();
            ask.input_preview = input_preview.to_owned();
            ask.clone()
        };
        self.emit(&ask);
        ask
    }

    /// Open a reply request. An older open reply request of the same session closes.
    ///
    /// A request whose `prompt_id` differs from the latest input prompt ID of its session comes from a turn that
    /// the user already continued, so it is created closed.
    pub fn create_reply(
        &self,
        session_id: &str,
        cwd: &str,
        message: &str,
        prompt_id: Option<&str>,
    ) -> SessionAsk {
        let (replaced, ask) = {
            let mut inner = self.inner();
            let now = (self.clock)();
            let stale = match (prompt_id, inner.input_prompt.get(session_id)) {
                (Some(prompt), Some((latest, _))) => latest != prompt,
                _ => false,
            };
            let old_ids: Vec<String> = if stale {
                Vec::new()
            } else {
                inner
                    .asks
                    .values()
                    .filter(|ask| {
                        ask.kind == SessionAskKind::Reply
                            && ask.session_id == session_id
                            && ask.state == SessionAskState::Open
                    })
                    .map(|ask| ask.id.clone())
                    .collect()
            };
            for id in &old_ids {
                inner.finish(id, SessionAskState::Closed, now);
            }
            let id = self.add(
                &mut inner,
                SessionAskKind::Reply,
                session_id,
                cwd,
                Vec::new(),
                message,
                REPLY_DEADLINE_S,
            );
            if stale {
                inner.finish(&id, SessionAskState::Closed, now);
            }
            let replaced: Vec<SessionAsk> =
                old_ids.iter().map(|old| inner.asks[old].clone()).collect();
            (replaced, inner.asks[&id].clone())
        };
        for old in &replaced {
            self.emit(old);
        }
        self.emit(&ask);
        ask
    }

    /// Renew the lease, then wait up to `timeout_s` for the ask to leave the open state.
    pub async fn wait(&self, ask_id: &str, timeout_s: f64) -> Result<SessionAsk, SessionAskError> {
        let notify = Arc::new(Notify::new());
        let waiter_id = self.next_waiter.fetch_add(1, Ordering::SeqCst);
        {
            let mut inner = self.inner();
            let state = inner.require(ask_id)?.state;
            if state != SessionAskState::Open {
                return Ok(inner.asks[ask_id].clone());
            }
            let now = (self.clock)();
            if let Some(ask) = inner.asks.get_mut(ask_id) {
                ask.lease_until = now + LEASE_S;
            }
            inner
                .waiters
                .entry(ask_id.to_owned())
                .or_default()
                .push((waiter_id, notify.clone()));
        }
        let guard = WaiterGuard {
            registry: self,
            ask_id: ask_id.to_owned(),
            waiter_id,
        };
        let _ = tokio::time::timeout(
            Duration::from_secs_f64(timeout_s.max(0.0)),
            notify.notified(),
        )
        .await;
        drop(guard);
        self.get(ask_id)
            .ok_or_else(|| SessionAskError::NotFound(ask_id.to_owned()))
    }

    /// Accept a full answer set for a tool question.
    ///
    /// A value is a label, a `", "`-join of labels, or free text for "Other". Any non-empty value up to 8192
    /// characters is valid, so the registry does not tell labels from free text.
    pub fn answer(
        &self,
        ask_id: &str,
        answers: &IndexMap<String, String>,
        source: AnswerSource,
    ) -> Result<SessionAsk, SessionAskError> {
        let ask = {
            let mut inner = self.inner();
            let now = (self.clock)();
            let current = inner.require_open(ask_id)?;
            if current.kind != SessionAskKind::Question {
                return Err(SessionAskError::Invalid(
                    "This ask takes a reply, not answers.".to_owned(),
                ));
            }
            let expected: HashSet<String> = current
                .questions
                .iter()
                .map(|item| match &item["question"] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect();
            let given: HashSet<String> = answers.keys().cloned().collect();
            if given != expected {
                return Err(SessionAskError::Invalid(
                    "Answer every question once and no other.".to_owned(),
                ));
            }
            for (question, value) in answers {
                if value.trim().is_empty() {
                    return Err(SessionAskError::Invalid(format!(
                        "The answer to {} is empty.",
                        crate::store::repr_str(question)
                    )));
                }
                if value.chars().count() > MAX_ANSWER_LENGTH {
                    return Err(SessionAskError::Invalid(format!(
                        "The answer to {} is longer than {MAX_ANSWER_LENGTH} characters.",
                        crate::store::repr_str(question)
                    )));
                }
            }
            current.answers = answers.clone();
            current.source = Some(source);
            inner.finish(ask_id, SessionAskState::Answered, now);
            inner.asks[ask_id].clone()
        };
        self.emit(&ask);
        Ok(ask)
    }

    pub fn send_reply(
        &self,
        ask_id: &str,
        text: &str,
        source: AnswerSource,
    ) -> Result<SessionAsk, SessionAskError> {
        let ask = {
            let mut inner = self.inner();
            let now = (self.clock)();
            let current = inner.require_open(ask_id)?;
            if current.kind != SessionAskKind::Reply {
                return Err(SessionAskError::Invalid(
                    "This ask takes answers, not a reply.".to_owned(),
                ));
            }
            if text.trim().is_empty() {
                return Err(SessionAskError::Invalid("The reply is empty.".to_owned()));
            }
            if text.chars().count() > MAX_ANSWER_LENGTH {
                return Err(SessionAskError::Invalid(format!(
                    "The reply is longer than {MAX_ANSWER_LENGTH} characters."
                )));
            }
            current.reply = text.to_owned();
            current.source = Some(source);
            inner.finish(ask_id, SessionAskState::Answered, now);
            inner.asks[ask_id].clone()
        };
        self.emit(&ask);
        Ok(ask)
    }

    pub fn resolve_permission(
        &self,
        ask_id: &str,
        verdict: &str,
        source: AnswerSource,
    ) -> Result<SessionAsk, SessionAskError> {
        let ask = {
            let mut inner = self.inner();
            let now = (self.clock)();
            let current = inner.require_open(ask_id)?;
            if current.kind != SessionAskKind::Permission || !matches!(verdict, "allow" | "deny") {
                return Err(SessionAskError::Invalid(
                    "Invalid permission verdict.".to_owned(),
                ));
            }
            current.verdict = Some(verdict.to_owned());
            current.source = Some(source);
            inner.finish(ask_id, SessionAskState::Answered, now);
            inner.asks[ask_id].clone()
        };
        self.emit(&ask);
        Ok(ask)
    }

    /// Close the open asks of a session. A `prompt_id` is recorded as its latest input prompt ID.
    pub fn close_session(&self, session_id: &str, prompt_id: Option<&str>) -> Vec<SessionAsk> {
        let closed = {
            let mut inner = self.inner();
            let now = (self.clock)();
            if let Some(prompt) = prompt_id {
                inner
                    .input_prompt
                    .insert(session_id.to_owned(), (prompt.to_owned(), now));
            }
            let ids: Vec<String> = inner
                .asks
                .values()
                .filter(|ask| ask.session_id == session_id && ask.state == SessionAskState::Open)
                .map(|ask| ask.id.clone())
                .collect();
            for id in &ids {
                inner.finish(id, SessionAskState::Closed, now);
            }
            ids.iter()
                .map(|id| inner.asks[id].clone())
                .collect::<Vec<_>>()
        };
        for ask in &closed {
            self.emit(ask);
        }
        closed
    }

    /// Convert a time on the registry clock to an ISO 8601 UTC text.
    pub fn utc_iso(&self, moment: f64) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros() as i64);
        let then = now - (((self.clock)() - moment) * 1_000_000.0).round() as i64;
        iso_utc(
            then.div_euclid(1_000_000),
            then.rem_euclid(1_000_000) as u32,
        )
    }

    pub fn get(&self, ask_id: &str) -> Option<SessionAsk> {
        self.inner().asks.get(ask_id).cloned()
    }

    pub fn open_asks(&self) -> Vec<SessionAsk> {
        self.inner()
            .asks
            .values()
            .filter(|ask| ask.state == SessionAskState::Open)
            .cloned()
            .collect()
    }

    /// Close the asks past their deadline or lease, then list the asks that are due for notification.
    ///
    /// An ask with an active `wait` keeps its lease until the wait ends. A tool question is due at once. A reply
    /// request is due after 120 s. Each ask is due once.
    pub fn sweep(&self) -> (Vec<SessionAsk>, Vec<SessionAsk>) {
        let mut ended = Vec::new();
        let mut due = Vec::new();
        {
            let mut inner = self.inner();
            let now = (self.clock)();
            let ids: Vec<String> = inner.asks.keys().cloned().collect();
            for id in ids {
                let waiting = inner
                    .waiters
                    .get(&id)
                    .is_some_and(|waiters| !waiters.is_empty());
                let ask = &inner.asks[&id];
                if ask.state != SessionAskState::Open {
                    continue;
                }
                if now >= ask.deadline {
                    inner.finish(&id, SessionAskState::Expired, now);
                    ended.push(inner.asks[&id].clone());
                } else if now >= ask.lease_until && !waiting {
                    inner.finish(&id, SessionAskState::Closed, now);
                    ended.push(inner.asks[&id].clone());
                } else if !ask.notified
                    && (ask.kind != SessionAskKind::Reply
                        || now - ask.created_at >= REPLY_NOTIFY_DELAY_S)
                    && let Some(ask) = inner.asks.get_mut(&id)
                {
                    ask.notified = true;
                    due.push(ask.clone());
                }
            }
            let live: HashSet<String> = inner
                .asks
                .values()
                .map(|ask| ask.session_id.clone())
                .collect();
            inner.input_prompt.retain(|session_id, (_, at)| {
                live.contains(session_id) || now - *at <= INPUT_PROMPT_RETENTION_S
            });
            let gone: Vec<String> = inner
                .finished_at
                .iter()
                .filter(|(_, at)| now - **at >= FINISHED_RETENTION_S)
                .map(|(id, _)| id.clone())
                .collect();
            for id in gone {
                inner.finished_at.remove(&id);
                inner.asks.shift_remove(&id);
            }
        }
        for ask in &ended {
            self.emit(ask);
        }
        (ended, due)
    }

    pub fn add_listener(&self, listener: Listener) {
        self.inner().listeners.push(listener);
    }

    /// Wake the waiters, publish the hub signal, and call the listeners. The caller holds no lock.
    fn emit(&self, ask: &SessionAsk) {
        let (waiters, listeners) = {
            let inner = self.inner();
            let waiters: Vec<Arc<Notify>> = if ask.state == SessionAskState::Open {
                Vec::new()
            } else {
                inner
                    .waiters
                    .get(&ask.id)
                    .map(|list| list.iter().map(|(_, notify)| notify.clone()).collect())
                    .unwrap_or_default()
            };
            (waiters, inner.listeners.clone())
        };
        self.hub.publish("", "session_question");
        for waiter in waiters {
            waiter.notify_one();
        }
        for listener in listeners {
            if catch_unwind(AssertUnwindSafe(|| listener(ask))).is_err() {
                tracing::warn!(
                    event = "session_ask.listener_failed",
                    "Session ask listener failed"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct TestClock(Mutex<f64>);

    impl TestClock {
        fn advance(&self, seconds: f64) {
            *self.0.lock().unwrap() += seconds;
        }
        fn now(&self) -> f64 {
            *self.0.lock().unwrap()
        }
    }

    impl SessionAskRegistry {
        fn set_lease_until(&self, ask_id: &str, value: f64) {
            self.inner().asks[ask_id].lease_until = value;
        }
        fn input_prompt_sessions(&self) -> Vec<String> {
            let mut sessions: Vec<String> = self.inner().input_prompt.keys().cloned().collect();
            sessions.sort();
            sessions
        }
    }

    fn questions() -> Vec<Value> {
        vec![
            json!({"question": "Which color?", "header": "Color", "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}], "multiSelect": false}),
            json!({"question": "Which sizes?", "header": "Size", "options": [{"label": "S", "description": "small"}, {"label": "M", "description": "medium"}, {"label": "L", "description": "large"}], "multiSelect": true}),
        ]
    }

    fn setup(timeout_s: u64) -> (Arc<SessionAskRegistry>, Arc<TestClock>, Arc<Hub>) {
        let clock = Arc::new(TestClock(Mutex::new(1000.0)));
        let hub = Hub::new();
        let source = clock.clone();
        let registry =
            SessionAskRegistry::with_clock(hub.clone(), timeout_s, Arc::new(move || source.now()));
        (registry, clock, hub)
    }

    fn question(registry: &SessionAskRegistry, session: &str) -> SessionAsk {
        registry.create_question(session, "/work", questions())
    }

    fn answers(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn standard() -> IndexMap<String, String> {
        answers(&[("Which color?", "Red"), ("Which sizes?", "S")])
    }

    fn ids(asks: &[SessionAsk]) -> Vec<String> {
        asks.iter().map(|ask| ask.id.clone()).collect()
    }

    fn state_of(registry: &SessionAskRegistry, ask: &SessionAsk) -> SessionAskState {
        registry.get(&ask.id).unwrap().state
    }

    #[test]
    fn create_question_sets_the_deadline_and_the_lease() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        assert_eq!(
            (
                ask.kind,
                ask.state,
                ask.session_id.as_str(),
                ask.cwd.as_str()
            ),
            (
                SessionAskKind::Question,
                SessionAskState::Open,
                "s1",
                "/work"
            )
        );
        assert_eq!(ask.questions, questions());
        assert_eq!(ask.deadline, clock.now() + 600.0);
        assert_eq!(ask.lease_until, clock.now() + 60.0);
        assert_eq!(registry.get(&ask.id), Some(ask.clone()));
        assert_eq!(registry.open_asks(), [ask]);
        assert_eq!(ask_id_len(&registry), 16);
    }

    fn ask_id_len(registry: &SessionAskRegistry) -> usize {
        registry.open_asks()[0].id.len()
    }

    #[test]
    fn create_reply_uses_the_fixed_deadline() {
        let (registry, clock, _) = setup(600);
        let ask = registry.create_reply("s1", "/work", "Continue?", None);
        assert_eq!(
            (ask.kind, ask.message.as_str()),
            (SessionAskKind::Reply, "Continue?")
        );
        assert_eq!(ask.deadline, clock.now() + 3540.0);
        assert_eq!(ask.lease_until, clock.now() + 60.0);
    }

    #[test]
    fn a_new_reply_closes_the_old_reply_of_the_same_session() {
        let (registry, _, _) = setup(600);
        let first = registry.create_reply("s1", "/w", "one", None);
        let other = registry.create_reply("s2", "/w", "other", None);
        let second = registry.create_reply("s1", "/w", "two", None);
        assert_eq!(state_of(&registry, &first), SessionAskState::Closed);
        assert_eq!(second.state, SessionAskState::Open);
        assert_eq!(other.state, SessionAskState::Open);
        assert_eq!(ids(&registry.open_asks()), [other.id, second.id]);
    }

    #[test]
    fn answer_accepts_labels_joined_labels_and_free_text() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let done = registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "Red"), ("Which sizes?", "S, L")]),
                AnswerSource::Dashboard,
            )
            .unwrap();
        assert_eq!(done.state, SessionAskState::Answered);
        assert_eq!(done.source, Some(AnswerSource::Dashboard));
        assert_eq!(
            done.answers,
            answers(&[("Which color?", "Red"), ("Which sizes?", "S, L")])
        );
        let other = question(&registry, "s1");
        let free = registry
            .answer(
                &other.id,
                &answers(&[("Which color?", "Green"), ("Which sizes?", "XXL, M")]),
                AnswerSource::Telegram,
            )
            .unwrap();
        assert_eq!(
            free.answers,
            answers(&[("Which color?", "Green"), ("Which sizes?", "XXL, M")])
        );
        assert_eq!(free.source, Some(AnswerSource::Telegram));
    }

    #[test]
    fn answer_rejects_invalid_sets_and_the_ask_stays_open() {
        let long = "x".repeat(8193);
        let cases: Vec<IndexMap<String, String>> = vec![
            answers(&[("Which color?", "Red")]),
            answers(&[("Which color?", "Red"), ("Which sizes?", "")]),
            answers(&[("Which color?", "   "), ("Which sizes?", "S")]),
            answers(&[
                ("Which color?", "Red"),
                ("Which sizes?", "S"),
                ("Extra?", "x"),
            ]),
            answers(&[("Which color?", "Red"), ("Unknown?", "S")]),
            answers(&[("Which color?", "Red"), ("Which sizes?", &long)]),
        ];
        for case in cases {
            let (registry, _, _) = setup(600);
            let ask = question(&registry, "s1");
            let error = registry
                .answer(&ask.id, &case, AnswerSource::Dashboard)
                .unwrap_err();
            assert!(matches!(error, SessionAskError::Invalid(_)), "{case:?}");
            assert_eq!(state_of(&registry, &ask), SessionAskState::Open);
        }
    }

    #[test]
    fn answer_messages_name_the_question() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let empty = registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "  "), ("Which sizes?", "S")]),
                AnswerSource::Dashboard,
            )
            .unwrap_err();
        assert_eq!(empty.to_string(), "The answer to 'Which color?' is empty.");
        let missing = registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "Red")]),
                AnswerSource::Dashboard,
            )
            .unwrap_err();
        assert_eq!(
            missing.to_string(),
            "Answer every question once and no other."
        );
    }

    #[test]
    fn answer_accepts_free_text_of_8192_characters() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let text = "x".repeat(8192);
        let done = registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", &text), ("Which sizes?", "M")]),
                AnswerSource::Dashboard,
            )
            .unwrap();
        assert_eq!(done.state, SessionAskState::Answered);
    }

    #[test]
    fn the_first_answer_wins_and_later_calls_fail() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "Red"), ("Which sizes?", "S")]),
                AnswerSource::Telegram,
            )
            .unwrap();
        let late = registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "Blue"), ("Which sizes?", "M")]),
                AnswerSource::Dashboard,
            )
            .unwrap_err();
        assert!(matches!(late, SessionAskError::Closed(_)));
        let stored = registry.get(&ask.id).unwrap();
        assert_eq!(stored.answers["Which color?"], "Red");
        assert_eq!(stored.source, Some(AnswerSource::Telegram));
        assert!(matches!(
            registry.answer("missing", &standard(), AnswerSource::Telegram),
            Err(SessionAskError::NotFound(_))
        ));
    }

    #[test]
    fn the_first_send_reply_wins_and_later_calls_fail() {
        let (registry, _, _) = setup(600);
        let ask = registry.create_reply("s1", "/w", "ok?", None);
        let done = registry
            .send_reply(&ask.id, "yes", AnswerSource::Dashboard)
            .unwrap();
        assert_eq!(
            (done.state, done.reply.as_str(), done.source),
            (
                SessionAskState::Answered,
                "yes",
                Some(AnswerSource::Dashboard)
            )
        );
        assert!(matches!(
            registry.send_reply(&ask.id, "no", AnswerSource::Telegram),
            Err(SessionAskError::Closed(_))
        ));
        assert!(matches!(
            registry.answer(&ask.id, &IndexMap::new(), AnswerSource::Telegram),
            Err(SessionAskError::Closed(_))
        ));
    }

    #[test]
    fn send_reply_rejects_empty_and_too_long_text_and_a_question() {
        let (registry, _, _) = setup(600);
        let ask = registry.create_reply("s1", "/w", "ok?", None);
        for text in ["  ".to_owned(), "x".repeat(8193)] {
            assert!(matches!(
                registry.send_reply(&ask.id, &text, AnswerSource::Dashboard),
                Err(SessionAskError::Invalid(_))
            ));
        }
        assert_eq!(state_of(&registry, &ask), SessionAskState::Open);
        let tool = question(&registry, "s1");
        assert!(matches!(
            registry.send_reply(&tool.id, "hi", AnswerSource::Dashboard),
            Err(SessionAskError::Invalid(_))
        ));
    }

    #[test]
    fn a_permission_takes_an_allow_or_deny_verdict() {
        let (registry, _, _) = setup(600);
        let ask = registry.create_permission("s1", "/w", "req-1", "Bash", "run ls", "ls -la");
        assert_eq!(
            (
                ask.kind,
                ask.request_id.as_str(),
                ask.tool_name.as_str(),
                ask.description.as_str(),
                ask.input_preview.as_str()
            ),
            (
                SessionAskKind::Permission,
                "req-1",
                "Bash",
                "run ls",
                "ls -la"
            )
        );
        assert!(matches!(
            registry.resolve_permission(&ask.id, "maybe", AnswerSource::Dashboard),
            Err(SessionAskError::Invalid(_))
        ));
        let done = registry
            .resolve_permission(&ask.id, "allow", AnswerSource::Telegram)
            .unwrap();
        assert_eq!(
            (done.state, done.verdict.as_deref()),
            (SessionAskState::Answered, Some("allow"))
        );
        let tool = question(&registry, "s1");
        assert!(matches!(
            registry.resolve_permission(&tool.id, "allow", AnswerSource::Dashboard),
            Err(SessionAskError::Invalid(_))
        ));
    }

    #[test]
    fn close_session_closes_only_the_open_asks_of_that_session() {
        let (registry, _, _) = setup(600);
        let mine = question(&registry, "s1");
        let reply = registry.create_reply("s1", "/w", "m", None);
        let theirs = question(&registry, "s2");
        let answered = question(&registry, "s1");
        registry
            .answer(&answered.id, &standard(), AnswerSource::Dashboard)
            .unwrap();
        let closed = registry.close_session("s1", None);
        assert_eq!(ids(&closed), [mine.id.clone(), reply.id.clone()]);
        let states: Vec<SessionAskState> = [&mine, &reply, &theirs, &answered]
            .iter()
            .map(|ask| state_of(&registry, ask))
            .collect();
        assert_eq!(
            states,
            [
                SessionAskState::Closed,
                SessionAskState::Closed,
                SessionAskState::Open,
                SessionAskState::Answered
            ]
        );
    }

    #[test]
    fn the_deadline_expires_the_ask() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        for _ in 0..10 {
            clock.advance(59.0);
            registry.set_lease_until(&ask.id, clock.now() + 60.0);
            assert!(registry.sweep().0.is_empty());
        }
        *clock.0.lock().unwrap() = ask.created_at + 600.0;
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        let (expired, _) = registry.sweep();
        assert_eq!(ids(&expired), std::slice::from_ref(&ask.id));
        assert_eq!(state_of(&registry, &ask), SessionAskState::Expired);
        assert!(registry.open_asks().is_empty());
    }

    #[test]
    fn the_lease_expires_and_closes_the_ask() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        clock.advance(59.0);
        assert!(registry.sweep().0.is_empty());
        clock.advance(1.0);
        let (closed, _) = registry.sweep();
        assert_eq!(ids(&closed), std::slice::from_ref(&ask.id));
        assert_eq!(state_of(&registry, &ask), SessionAskState::Closed);
    }

    #[tokio::test]
    async fn wait_renews_the_lease() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        clock.advance(50.0);
        let result = registry.wait(&ask.id, 0.01).await.unwrap();
        assert_eq!(result.id, ask.id);
        assert_eq!(result.state, SessionAskState::Open);
        assert_eq!(result.lease_until, clock.now() + 60.0);
        clock.advance(59.0);
        assert!(registry.sweep().0.is_empty());
    }

    #[tokio::test]
    async fn wait_returns_when_an_answer_arrives() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let waiter = tokio::spawn({
            let (registry, id) = (registry.clone(), ask.id.clone());
            async move { registry.wait(&id, 5.0).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        registry
            .answer(
                &ask.id,
                &answers(&[("Which color?", "Blue"), ("Which sizes?", "M")]),
                AnswerSource::Telegram,
            )
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result.state, SessionAskState::Answered);
    }

    #[tokio::test]
    async fn wait_returns_when_the_session_closes_and_does_not_block_other_calls() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let waiter = tokio::spawn({
            let (registry, id) = (registry.clone(), ask.id.clone());
            async move { registry.wait(&id, 5.0).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(registry.open_asks().len(), 1);
        registry.close_session("s1", None);
        let result = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result.state, SessionAskState::Closed);
    }

    #[tokio::test]
    async fn wait_on_an_unknown_ask_fails_and_a_closed_ask_returns_at_once() {
        let (registry, _, _) = setup(600);
        assert!(matches!(
            registry.wait("nope", 0.01).await,
            Err(SessionAskError::NotFound(_))
        ));
        let ask = question(&registry, "s1");
        registry.close_session("s1", None);
        let result = tokio::time::timeout(Duration::from_secs(1), registry.wait(&ask.id, 5.0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.state, SessionAskState::Closed);
    }

    #[test]
    fn a_tool_question_is_due_at_once_and_one_time() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let (ended, due) = registry.sweep();
        assert!(ended.is_empty());
        assert_eq!(ids(&due), std::slice::from_ref(&ask.id));
        assert!(registry.get(&ask.id).unwrap().notified);
        let (ended, due) = registry.sweep();
        assert!(ended.is_empty() && due.is_empty());
    }

    #[test]
    fn a_reply_request_is_due_after_120_seconds_one_time() {
        let (registry, clock, _) = setup(600);
        let ask = registry.create_reply("s1", "/w", "m", None);
        clock.advance(119.0);
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        let (_, due) = registry.sweep();
        assert!(due.is_empty());
        clock.advance(1.0);
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        let (_, due) = registry.sweep();
        assert_eq!(ids(&due), std::slice::from_ref(&ask.id));
        clock.advance(5.0);
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        assert!(registry.sweep().1.is_empty());
    }

    #[test]
    fn a_closed_reply_is_never_due() {
        let (registry, clock, _) = setup(600);
        registry.create_reply("s1", "/w", "m", None);
        registry.close_session("s1", None);
        clock.advance(200.0);
        let (ended, due) = registry.sweep();
        assert!(ended.is_empty() && due.is_empty());
    }

    #[test]
    fn the_reply_deadline_is_3540_seconds() {
        let (registry, clock, _) = setup(30);
        let ask = registry.create_reply("s1", "/w", "m", None);
        clock.advance(3539.0);
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        assert!(registry.sweep().0.is_empty());
        clock.advance(1.0);
        registry.set_lease_until(&ask.id, clock.now() + 60.0);
        let (ended, _) = registry.sweep();
        assert_eq!(ids(&ended), std::slice::from_ref(&ask.id));
        assert_eq!(state_of(&registry, &ask), SessionAskState::Expired);
    }

    #[test]
    fn the_listener_runs_after_create_and_each_state_change_and_a_panic_is_isolated() {
        let (registry, _, _) = setup(600);
        let seen: Arc<Mutex<Vec<(String, SessionAskState)>>> = Arc::default();
        registry.add_listener(Arc::new(|_| panic!("listener failure")));
        let sink = seen.clone();
        registry.add_listener(Arc::new(move |ask| {
            sink.lock().unwrap().push((ask.id.clone(), ask.state));
        }));
        let ask = question(&registry, "s1");
        registry
            .answer(&ask.id, &standard(), AnswerSource::Dashboard)
            .unwrap();
        let reply = registry.create_reply("s1", "/w", "m", None);
        registry.close_session("s1", None);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                (ask.id.clone(), SessionAskState::Open),
                (ask.id.clone(), SessionAskState::Answered),
                (reply.id.clone(), SessionAskState::Open),
                (reply.id.clone(), SessionAskState::Closed),
            ]
        );
    }

    #[tokio::test]
    async fn the_hub_publishes_session_question_on_create_and_on_state_change() {
        let (registry, _, hub) = setup(600);
        let subscription = hub.subscribe_all();
        let ask = question(&registry, "s1");
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(
            subscription.drain(),
            [(String::new(), "session_question".to_owned())]
        );
        subscription.clear();
        registry
            .answer(&ask.id, &standard(), AnswerSource::Dashboard)
            .unwrap();
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(
            subscription.drain(),
            [(String::new(), "session_question".to_owned())]
        );
    }

    #[tokio::test]
    async fn an_active_wait_keeps_the_lease_while_the_wait_runs() {
        for wait_s in [30.0, 120.0] {
            let (registry, clock, _) = setup(600);
            let ask = question(&registry, "s1");
            let waiter = tokio::spawn({
                let (registry, id) = (registry.clone(), ask.id.clone());
                async move { registry.wait(&id, 5.0).await }
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            clock.advance(wait_s);
            assert!(registry.sweep().0.is_empty());
            assert_eq!(state_of(&registry, &ask), SessionAskState::Open);
            registry.close_session("s1", None);
            waiter.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn the_lease_runs_from_the_end_of_the_wait() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        let waiter = tokio::spawn({
            let (registry, id) = (registry.clone(), ask.id.clone());
            async move { registry.wait(&id, 0.05).await }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        clock.advance(100.0);
        waiter.await.unwrap().unwrap();
        assert_eq!(
            registry.get(&ask.id).unwrap().lease_until,
            clock.now() + 60.0
        );
        clock.advance(61.0);
        assert_eq!(ids(&registry.sweep().0), std::slice::from_ref(&ask.id));
    }

    #[tokio::test]
    async fn a_dropped_wait_removes_its_waiter_and_renews_the_lease() {
        let (registry, clock, _) = setup(600);
        let ask = question(&registry, "s1");
        let waiter = tokio::spawn({
            let (registry, id) = (registry.clone(), ask.id.clone());
            async move { registry.wait(&id, 30.0).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        clock.advance(100.0);
        waiter.abort();
        let _ = waiter.await;
        assert!(registry.inner().waiters.is_empty());
        assert_eq!(
            registry.get(&ask.id).unwrap().lease_until,
            clock.now() + 60.0
        );
    }

    #[test]
    fn create_reply_closes_the_old_reply_and_adds_the_new_one_in_one_lock_section() {
        let (registry, _, _) = setup(600);
        let first = registry.create_reply("s1", "/w", "one", None);
        let listener_registry = registry.clone();
        let open_at_emit: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let sink = open_at_emit.clone();
        registry.add_listener(Arc::new(move |_| {
            sink.lock()
                .unwrap()
                .push(ids(&listener_registry.open_asks()));
        }));
        let second = registry.create_reply("s1", "/w", "two", None);
        assert_eq!(state_of(&registry, &first), SessionAskState::Closed);
        assert_eq!(second.state, SessionAskState::Open);
        // The first emit already shows the old ask closed and the new one open.
        assert_eq!(open_at_emit.lock().unwrap()[0], [second.id]);
    }

    #[test]
    fn racing_threads_leave_one_open_reply() {
        let (registry, _, _) = setup(600);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let (registry, barrier) = (registry.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    registry.create_reply("s1", "/w", &index.to_string(), None);
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(registry.open_asks().len(), 1);
    }

    #[tokio::test]
    async fn every_waiter_wakes_when_the_ask_closes() {
        let (registry, _, _) = setup(600);
        let ask = question(&registry, "s1");
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let (registry, id) = (registry.clone(), ask.id.clone());
                tokio::spawn(async move { registry.wait(&id, 5.0).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(20)).await;
        registry.close_session("s1", None);
        for waiter in waiters {
            let result = tokio::time::timeout(Duration::from_secs(1), waiter)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(result.state, SessionAskState::Closed);
        }
    }

    #[tokio::test]
    async fn a_reply_with_another_prompt_id_than_the_latest_input_is_closed_at_once() {
        let (registry, clock, hub) = setup(600);
        registry.close_session("s1", Some("p2"));
        let subscription = hub.subscribe_all();
        let ask = registry.create_reply("s1", "/w", "late", Some("p1"));
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(
            subscription.drain(),
            [(String::new(), "session_question".to_owned())]
        );
        assert_eq!(ask.state, SessionAskState::Closed);
        assert!(registry.open_asks().is_empty());
        clock.advance(200.0);
        let (ended, due) = registry.sweep();
        assert!(ended.is_empty() && due.is_empty());
        let waited = tokio::time::timeout(Duration::from_secs(1), registry.wait(&ask.id, 5.0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(waited.state, SessionAskState::Closed);
    }

    #[test]
    fn a_reply_with_the_same_prompt_id_stays_open() {
        let (registry, _, _) = setup(600);
        registry.close_session("s1", Some("p2"));
        let ask = registry.create_reply("s1", "/w", "now", Some("p2"));
        assert_eq!(ask.state, SessionAskState::Open);
        assert_eq!(registry.open_asks(), [ask]);
    }

    #[test]
    fn a_reply_without_a_prompt_id_or_a_recorded_input_stays_open() {
        let (registry, _, _) = setup(600);
        assert_eq!(
            registry.create_reply("s1", "/w", "a", Some("p1")).state,
            SessionAskState::Open
        );
        registry.close_session("s2", Some("p9"));
        assert_eq!(
            registry.create_reply("s2", "/w", "b", None).state,
            SessionAskState::Open
        );
        assert_eq!(
            registry.create_reply("s3", "/w", "c", Some("p1")).state,
            SessionAskState::Open
        );
    }

    #[test]
    fn a_close_without_a_prompt_id_keeps_the_recorded_prompt_id() {
        let (registry, _, _) = setup(600);
        registry.close_session("s1", Some("p2"));
        registry.close_session("s1", None);
        assert_eq!(
            registry.create_reply("s1", "/w", "x", Some("p1")).state,
            SessionAskState::Closed
        );
    }

    #[tokio::test]
    async fn the_input_prompt_entry_drops_after_3600_seconds_without_asks() {
        let (registry, clock, _) = setup(600);
        registry.close_session("s1", Some("p1"));
        registry.close_session("s2", Some("p2"));
        let kept = registry.create_reply("s2", "/w", "m", Some("p2"));
        // An active wait keeps the ask past its 60 s lease, until its 3540 s deadline.
        let waiter = tokio::spawn({
            let (registry, id) = (registry.clone(), kept.id.clone());
            async move { registry.wait(&id, 5.0).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        clock.advance(3599.0);
        registry.sweep();
        assert_eq!(registry.input_prompt_sessions(), ["s1", "s2"]);
        clock.advance(2.0);
        registry.sweep();
        // "s1" has no ask and its entry is older than 3600 s. "s2" still has an ask in the registry.
        assert_eq!(state_of(&registry, &kept), SessionAskState::Expired);
        assert_eq!(registry.input_prompt_sessions(), ["s2"]);
        waiter.await.unwrap().unwrap();
        clock.advance(400.0);
        registry.sweep();
        assert_eq!(registry.get(&kept.id), None);
        registry.sweep();
        assert!(registry.input_prompt_sessions().is_empty());
    }

    #[test]
    fn utc_iso_moves_back_by_the_clock_difference() {
        let (registry, clock, _) = setup(600);
        let now = registry.utc_iso(clock.now());
        let back = registry.utc_iso(clock.now() - 3600.0);
        assert!(now.ends_with("+00:00") && back.ends_with("+00:00"));
        assert_ne!(now, back);
        assert!(now > back);
    }
}
