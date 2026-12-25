//! Port of `server/src/refract/telegram/relay.py`: the relay of session asks to one Telegram private chat.
//!
//! One worker thread long-polls the Bot API and sends every outbound call, so the event loop never blocks and the relay
//! state needs no lock. The registry listener and `on_due` only queue work.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use indexmap::IndexMap;
use refract_agent_cli::transport::BoxFuture;
use serde_json::{Value, json};

use super::bot::{Stop, TelegramBotClient, TelegramBotError, shown};
use crate::runtime::{RelayFactory, SessionAskRelay};
use crate::scheduling::session_asks::{
    AnswerSource, MAX_ANSWER_LENGTH, SessionAsk, SessionAskError, SessionAskKind,
    SessionAskRegistry, SessionAskState,
};

const POLL_TIMEOUT_S: u64 = 3;
const BACKOFF_START_S: f64 = 1.0;
const BACKOFF_MAX_S: f64 = 30.0;
pub const MAX_MESSAGE_CHARS: usize = 4096;
pub const MAX_BUTTON_CHARS: usize = 60;
pub const CUT_NOTE: &str = "\n\n[Text cut. The full text is in the dashboard.]";
const MAX_LISTED_OPTIONS: usize = 150;
/// The message index of the ForceReply prompt of question `n` is this number plus `n`.
const PROMPT_INDEX: usize = 1000;
const HTML: Option<&str> = Some("HTML");
const PROMPT_TEXT: &str = "Reply to this message to answer.";
const CLOSED: &str = "🚫 Closed";

type Outcome = Result<(), TelegramBotError>;

/// A part of a message.
enum Part {
    /// A fixed part with its tags.
    Fixed(String),
    /// Text of a session, which is cut to fit and escaped.
    Text(String),
}

fn fixed(text: impl Into<String>) -> Part {
    Part::Fixed(text.into())
}

fn text(text: impl Into<String>) -> Part {
    Part::Text(text.into())
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

/// Fit the session text before it is escaped, and keep every fixed tag.
fn format(parts: &[Part]) -> String {
    let render = |limit: usize| {
        let mut result = String::new();
        let mut remaining = limit;
        for part in parts {
            match part {
                Part::Fixed(text) => result.push_str(text),
                Part::Text(text) => {
                    for c in text.chars().take(remaining) {
                        remaining -= 1;
                        match c {
                            '&' => result.push_str("&amp;"),
                            '<' => result.push_str("&lt;"),
                            '>' => result.push_str("&gt;"),
                            c => result.push(c),
                        }
                    }
                }
            }
        }
        result
    };
    let size = parts
        .iter()
        .map(|part| match part {
            Part::Fixed(_) => 0,
            Part::Text(text) => chars(text),
        })
        .sum();
    let full = render(size);
    if chars(&full) <= MAX_MESSAGE_CHARS {
        return full;
    }
    let (mut low, mut high) = (0, size);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if chars(&render(middle)) + chars(CUT_NOTE) <= MAX_MESSAGE_CHARS {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    render(low) + CUT_NOTE
}

/// Python `str(value)` of a field that holds text.
fn string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn options(question: &Value) -> &[Value] {
    question["options"].as_array().map_or(&[], Vec::as_slice)
}

fn is_multi(question: &Value) -> bool {
    question["multiSelect"].as_bool().unwrap_or(false)
}

fn source_name(ask: &SessionAsk) -> &'static str {
    if ask.source == Some(AnswerSource::Dashboard) {
        "dashboard"
    } else {
        "Telegram"
    }
}

/// The Telegram state of one ask. Only the worker thread touches it.
#[derive(Default)]
struct Sent {
    ask_id: String,
    short_id: String,
    /// The message ID of each question index.
    message_ids: BTreeMap<usize, i64>,
    /// The toggled options of each question with several choices.
    picks: HashMap<usize, BTreeSet<usize>>,
    /// The committed value of each question.
    draft: BTreeMap<usize, String>,
    /// The question index of each ForceReply message.
    prompts: HashMap<i64, usize>,
}

enum Work {
    Send(SessionAsk),
    Close(SessionAsk),
}

/// Sends the session asks to one user and turns taps and replies into registry answers.
pub struct TelegramRelay {
    registry: Arc<SessionAskRegistry>,
    stop: Arc<Stop>,
    work: Sender<Work>,
    /// The worker before its start.
    idle: Mutex<Option<Worker>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TelegramRelay {
    /// `client` must use the same `stop`, so that a stop request wakes its rate-limit waits.
    pub fn new(
        registry: Arc<SessionAskRegistry>,
        client: Arc<TelegramBotClient>,
        stop: Arc<Stop>,
        user_id: i64,
    ) -> Self {
        let (work, queue) = channel();
        let sleeper = stop.clone();
        let worker = Worker {
            registry: registry.clone(),
            client,
            user_id,
            stop: stop.clone(),
            queue,
            poll_timeout_s: POLL_TIMEOUT_S,
            sleep: Box::new(move |seconds| sleeper.wait(seconds)),
            sent: IndexMap::new(),
        };
        Self {
            registry,
            stop,
            work,
            idle: Mutex::new(Some(worker)),
            thread: Mutex::new(None),
        }
    }

    pub fn running(&self) -> bool {
        locked(&self.thread)
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    fn begin(&self) {
        let Some(mut worker) = locked(&self.idle).take() else {
            return;
        };
        let (stop, work) = (self.stop.clone(), Mutex::new(self.work.clone()));
        self.registry.add_listener(Arc::new(move |ask| {
            if ask.state != SessionAskState::Open && !stop.is_set() {
                let _ = locked(&work).send(Work::Close(ask.clone()));
            }
        }));
        let thread = std::thread::Builder::new()
            .name("refract-telegram".to_owned())
            .spawn(move || worker.run());
        match thread {
            Ok(thread) => *locked(&self.thread) = Some(thread),
            Err(_) => tracing::error!(
                event = "telegram.relay.stopped",
                "Telegram relay did not start"
            ),
        }
    }
}

impl SessionAskRelay for TelegramRelay {
    fn start(&self) -> BoxFuture<'_, ()> {
        self.begin();
        Box::pin(std::future::ready(()))
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        self.stop.set();
        let thread = locked(&self.thread).take();
        Box::pin(async move {
            if let Some(thread) = thread {
                let _ = tokio::task::spawn_blocking(move || thread.join()).await;
            }
        })
    }

    /// Queue an ask for sending. The sweep calls this once for each due ask.
    fn on_due(&self, ask: &SessionAsk) {
        if !self.stop.is_set() {
            let _ = self.work.send(Work::Send(ask.clone()));
        }
    }
}

/// The relay for the runtime. It exists only when both the token and `[telegram] user_id` exist. The client alone
/// holds the token.
pub fn relay_factory(
    token: Option<&str>,
    user_id: Option<i64>,
) -> Result<Option<RelayFactory>, String> {
    let token = token.map(str::trim).filter(|token| !token.is_empty());
    let missing = match (token, user_id) {
        (Some(token), Some(user_id)) => {
            let stop = Arc::new(Stop::default());
            let client = Arc::new(TelegramBotClient::new(token, stop.clone())?);
            return Ok(Some(Arc::new(move |registry| {
                Arc::new(TelegramRelay::new(
                    registry,
                    client.clone(),
                    stop.clone(),
                    user_id,
                ))
            })));
        }
        (Some(_), None) => "[telegram] user_id",
        (None, Some(_)) => "REFRACT_TELEGRAM_BOT_TOKEN",
        (None, None) => return Ok(None),
    };
    tracing::warn!(
        event = "telegram.relay.disabled",
        "Telegram bot is off because {missing} is missing"
    );
    Ok(None)
}

struct Worker {
    registry: Arc<SessionAskRegistry>,
    client: Arc<TelegramBotClient>,
    user_id: i64,
    stop: Arc<Stop>,
    queue: Receiver<Work>,
    poll_timeout_s: u64,
    /// Waits some seconds. It returns true when the stop request ended the wait.
    sleep: Box<dyn Fn(f64) -> bool + Send>,
    sent: IndexMap<String, Sent>,
}

impl Worker {
    fn run(&mut self) {
        let mut backoff = BACKOFF_START_S;
        let mut offset = None;
        while !self.stop.is_set() {
            self.drain();
            let updates = match self.client.get_updates(offset, self.poll_timeout_s) {
                Ok(updates) => updates,
                Err(error) if error.is_fatal() => return self.fatal(&error),
                Err(_) => {
                    if (self.sleep)(backoff) {
                        return;
                    }
                    backoff = (backoff * 2.0).min(BACKOFF_MAX_S);
                    continue;
                }
            };
            backoff = BACKOFF_START_S;
            for update in updates {
                if let Some(id) = update["update_id"].as_i64() {
                    offset = Some(id + 1);
                }
                self.guard(|worker| worker.handle(&update));
            }
            self.drain();
        }
    }

    fn fatal(&self, error: &TelegramBotError) {
        if !self.stop.is_set() {
            tracing::error!(
                event = "telegram.relay.stopped",
                status_code = error.status_code,
                "Telegram relay stopped (HTTP {})",
                shown(error.status_code)
            );
        }
        self.stop.set();
    }

    /// Run one unit of work. A Bot API error stops the relay only when it is fatal, and one bad update never ends it.
    fn guard(&mut self, work: impl FnOnce(&mut Self) -> Outcome) {
        match catch_unwind(AssertUnwindSafe(|| work(self))) {
            Ok(Ok(())) => {}
            Ok(Err(error)) if error.is_fatal() => self.fatal(&error),
            Ok(Err(error)) => tracing::warn!(
                event = "telegram.relay.call_failed",
                method = error.method,
                status_code = error.status_code,
                "Telegram call {} failed",
                error.method
            ),
            Err(_) => tracing::warn!(
                event = "telegram.relay.work_failed",
                "Telegram relay work failed"
            ),
        }
    }

    fn drain(&mut self) {
        while !self.stop.is_set() {
            match self.queue.try_recv() {
                Ok(Work::Send(ask)) => self.guard(|worker| worker.send_ask(&ask)),
                Ok(Work::Close(ask)) => self.close_ask(&ask),
                Err(_) => return,
            }
        }
    }

    // Outbound

    fn send_ask(&mut self, ask: &SessionAsk) -> Outcome {
        let open = |ask: SessionAsk| ask.state == SessionAskState::Open;
        if !self.registry.get(&ask.id).is_some_and(open) || self.sent.contains_key(&ask.id) {
            return Ok(());
        }
        let short: String = ask.id.chars().take(8).collect();
        self.sent.insert(
            ask.id.clone(),
            Sent {
                ask_id: ask.id.clone(),
                short_id: short.clone(),
                ..Sent::default()
            },
        );
        let project = Path::new(&ask.cwd).file_name().map_or_else(
            || "session".into(),
            |name| name.to_string_lossy().into_owned(),
        );
        let icon = if ask.kind == SessionAskKind::Reply {
            "💬"
        } else {
            "❓"
        };
        let prefix = || {
            vec![
                fixed(format!("{icon} <b>Claude Code</b> in <code>")),
                text(project.clone()),
                fixed("</code>"),
            ]
        };
        let mut parts = prefix();
        match ask.kind {
            SessionAskKind::Reply => {
                parts.extend([
                    fixed(" is waiting for your reply\n\n<blockquote expandable>"),
                    text(&ask.message),
                    fixed("</blockquote>"),
                ]);
                self.send(&ask.id, 0, &format(&parts), None)?;
                self.send_prompt(&ask.id, 0)?;
            }
            SessionAskKind::Permission => {
                parts.extend([
                    fixed(" requests permission\n\n<b>Tool:</b> "),
                    text(&ask.tool_name),
                    fixed("\n"),
                    text(&ask.description),
                    fixed("\n\n<pre>"),
                    text(&ask.input_preview),
                    fixed("</pre>"),
                ]);
                let markup = json!({"inline_keyboard": [[
                    {"text": "Allow", "callback_data": format!("p:{short}:allow:0")},
                    {"text": "Deny", "callback_data": format!("p:{short}:deny:0")},
                ]]});
                self.send(&ask.id, 0, &format(&parts), Some(markup))?;
            }
            SessionAskKind::Question => {
                for (index, question) in ask.questions.iter().enumerate() {
                    let mut parts = prefix();
                    parts.extend(question_parts(question, index, ask.questions.len()));
                    let markup = keyboard(&self.sent[&ask.id], ask, index);
                    self.send(&ask.id, index, &format(&parts), Some(markup))?;
                }
            }
        }
        Ok(())
    }

    /// Send the message that the user replies to with free text.
    fn send_prompt(&mut self, ask_id: &str, question: usize) -> Outcome {
        let index = PROMPT_INDEX + question;
        self.send(
            ask_id,
            index,
            PROMPT_TEXT,
            Some(json!({"force_reply": true})),
        )?;
        if let Some(sent) = self.sent.get_mut(ask_id)
            && let Some(message_id) = sent.message_ids.get(&index)
        {
            sent.prompts.insert(*message_id, question);
        }
        Ok(())
    }

    fn send(&mut self, ask_id: &str, index: usize, text: &str, markup: Option<Value>) -> Outcome {
        let reply = self.client.send_message(self.user_id, text, markup, HTML)?;
        if let Some(message_id) = reply["result"]["message_id"].as_i64()
            && let Some(sent) = self.sent.get_mut(ask_id)
        {
            sent.message_ids.insert(index, message_id);
        }
        Ok(())
    }

    fn say(&self, text: &str) -> Outcome {
        self.client
            .send_message(self.user_id, text, None, HTML)
            .map(drop)
    }

    fn close_ask(&mut self, ask: &SessionAsk) {
        let Some(sent) = self.sent.shift_remove(&ask.id) else {
            return;
        };
        for (index, message_id) in sent.message_ids {
            if sent.prompts.contains_key(&message_id) {
                continue;
            }
            self.guard(|worker| {
                let text = worker.closed_text(ask, index);
                let edited =
                    worker
                        .client
                        .edit_message_text(worker.user_id, message_id, &text, None, HTML);
                edited.map(drop)
            });
        }
    }

    fn closed_text(&self, ask: &SessionAsk, index: usize) -> String {
        use SessionAskState::{Answered, Expired};
        match (ask.kind, ask.state) {
            (SessionAskKind::Permission, Answered) => format!(
                "✅ Permission {} in {}",
                ask.verdict.as_deref().unwrap_or("None"),
                source_name(ask)
            ),
            (SessionAskKind::Question, Answered) => {
                let question = ask
                    .questions
                    .get(index)
                    .map(|question| string(&question["question"]));
                let answer = question.and_then(|question| ask.answers.get(&question));
                format(&[
                    fixed(format!("✅ Answered in {}: <b>", source_name(ask))),
                    text(answer.map_or("", String::as_str)),
                    fixed("</b>"),
                ])
            }
            (SessionAskKind::Reply, Answered) if ask.source == Some(AnswerSource::Dashboard) => {
                "✅ Replied in dashboard".to_owned()
            }
            (SessionAskKind::Reply, Answered) => "✅ Replied".to_owned(),
            (SessionAskKind::Question, Expired) => "⏰ Expired, answer in terminal".to_owned(),
            (_, Expired) => "⏰ Expired".to_owned(),
            (SessionAskKind::Reply, _) => {
                let replaced = self.registry.open_asks().iter().any(|other| {
                    other.kind == SessionAskKind::Reply && other.session_id == ask.session_id
                });
                if replaced {
                    CLOSED
                } else {
                    "⌨️ Answered in terminal"
                }
                .to_owned()
            }
            _ => CLOSED.to_owned(),
        }
    }

    // Inbound

    fn handle(&mut self, update: &Value) -> Outcome {
        if update["callback_query"].is_object() {
            self.on_callback(&update["callback_query"])
        } else if update["message"].is_object() {
            self.on_message(&update["message"])
        } else {
            Ok(())
        }
    }

    /// Accept only the configured user in a private chat.
    fn is_owner(&self, sender: &Value, chat: &Value) -> bool {
        sender["id"].as_i64() == Some(self.user_id)
            && chat["type"] == "private"
            && chat["id"].as_i64() == Some(self.user_id)
    }

    /// Show `text` on the tapped button.
    fn notice(&self, query_id: &str, text: &str) -> Outcome {
        self.client.answer_callback_query(query_id, text).map(drop)
    }

    fn set_keyboard(&self, message_id: i64, markup: Option<Value>) -> Outcome {
        self.client
            .edit_message_reply_markup(self.user_id, message_id, markup)
            .map(drop)
    }

    fn on_callback(&mut self, callback: &Value) -> Outcome {
        let origin = &callback["message"];
        if !self.is_owner(&callback["from"], &origin["chat"]) {
            return Ok(());
        }
        let query_id = match &callback["id"] {
            Value::Null => String::new(),
            id => string(id),
        };
        let Some(message_id) = origin["message_id"].as_i64() else {
            return Ok(());
        };
        let data = callback["data"].as_str().unwrap_or_default();
        let parts: Vec<&str> = data.split(':').collect();
        let sent = match parts.as_slice() {
            [_, short, _, _] => self.sent.values().find(|sent| sent.short_id == *short),
            _ => None,
        };
        let ask = sent
            .and_then(|sent| self.registry.get(&sent.ask_id))
            .filter(|ask| ask.state == SessionAskState::Open);
        let (Some(sent), Some(ask), &[action, _, first, second]) = (sent, ask, parts.as_slice())
        else {
            self.notice(&query_id, "Closed")?;
            return self.set_keyboard(message_id, None);
        };
        match ask.kind {
            SessionAskKind::Permission => {
                let valid = action == "p"
                    && matches!(first, "allow" | "deny")
                    && second == "0"
                    && sent.message_ids.get(&0) == Some(&message_id);
                if !valid {
                    return self.notice(&query_id, "Invalid");
                }
                let notice =
                    match self
                        .registry
                        .resolve_permission(&ask.id, first, AnswerSource::Telegram)
                    {
                        Ok(_) => "Saved",
                        Err(SessionAskError::Invalid(_)) => {
                            return self.notice(&query_id, "Invalid");
                        }
                        Err(_) => "Closed",
                    };
                self.notice(&query_id, notice)?;
                self.set_keyboard(message_id, None)
            }
            SessionAskKind::Reply => self.notice(&query_id, "Invalid"),
            SessionAskKind::Question => {
                self.on_choice(&ask, message_id, &query_id, action, (first, second))
            }
        }
    }

    fn on_choice(
        &mut self,
        ask: &SessionAsk,
        message_id: i64,
        query_id: &str,
        action: &str,
        (question, option): (&str, &str),
    ) -> Outcome {
        let numbers = question
            .parse::<usize>()
            .ok()
            .zip(option.parse::<usize>().ok());
        let chosen =
            numbers.and_then(|(index, option)| Some((index, option, ask.questions.get(index)?)));
        let Some((index, option, question)) = chosen.filter(|(_, option, question)| match action {
            "s" | "t" => *option < options(question).len(),
            "d" | "o" => true,
            _ => false,
        }) else {
            return self.notice(query_id, "Invalid");
        };
        let Some(sent) = self.sent.get_mut(&ask.id) else {
            return Ok(());
        };
        if sent.draft.contains_key(&index) {
            return self.notice(query_id, "Already answered");
        }
        let labels = match action {
            "o" => {
                self.notice(query_id, "")?;
                return self.send_prompt(&ask.id, index);
            }
            "t" => {
                let picks = sent.picks.entry(index).or_default();
                if !picks.remove(&option) {
                    picks.insert(option);
                }
                let markup = keyboard(sent, ask, index);
                self.notice(query_id, "")?;
                return self.set_keyboard(message_id, Some(markup));
            }
            "d" => picked_labels(sent, question, index),
            _ => vec![string(&options(question)[option]["label"])],
        };
        if labels.is_empty() {
            return self.notice(query_id, "Select an option first.");
        }
        sent.draft.insert(index, labels.join(", "));
        self.notice(query_id, "Saved")?;
        self.set_keyboard(message_id, None)?;
        self.commit(ask)
    }

    fn on_message(&mut self, message: &Value) -> Outcome {
        if !self.is_owner(&message["from"], &message["chat"]) {
            return Ok(());
        }
        let (Some(text_), Some(target)) = (
            message["text"].as_str(),
            message["reply_to_message"]["message_id"].as_i64(),
        ) else {
            return Ok(());
        };
        let found = self
            .sent
            .values()
            .find_map(|sent| Some((sent.ask_id.clone(), *sent.prompts.get(&target)?)));
        let Some((ask_id, index)) = found else {
            return Ok(());
        };
        let Some(ask) = self
            .registry
            .get(&ask_id)
            .filter(|ask| ask.state == SessionAskState::Open)
        else {
            return self.say(CLOSED);
        };
        if ask.kind == SessionAskKind::Reply {
            return match self
                .registry
                .send_reply(&ask_id, text_, AnswerSource::Telegram)
            {
                Ok(_) => Ok(()),
                Err(SessionAskError::Invalid(reason)) => self.say(&format(&[text(reason)])),
                Err(_) => self.say(CLOSED),
            };
        }
        if text_.trim().is_empty() || chars(text_) > MAX_ANSWER_LENGTH {
            return self.say(&format!("Send 1 to {MAX_ANSWER_LENGTH} characters."));
        }
        let Some(sent) = self.sent.get_mut(&ask_id) else {
            return Ok(());
        };
        let mut labels = picked_labels(sent, &ask.questions[index], index);
        labels.push(text_.to_owned());
        sent.draft.insert(index, labels.join(", "));
        if let Some(message_id) = sent.message_ids.get(&index).copied() {
            self.set_keyboard(message_id, None)?;
        }
        self.commit(&ask)
    }

    /// Commit all answers in one step when every question has one.
    fn commit(&self, ask: &SessionAsk) -> Outcome {
        let draft = &self.sent[&ask.id].draft;
        if draft.len() < ask.questions.len() {
            return Ok(());
        }
        let answers = ask
            .questions
            .iter()
            .zip(draft.values())
            .map(|(question, answer)| (string(&question["question"]), answer.clone()))
            .collect();
        match self
            .registry
            .answer(&ask.id, &answers, AnswerSource::Telegram)
        {
            Ok(_) => Ok(()),
            Err(SessionAskError::Invalid(reason)) => {
                tracing::warn!(
                    event = "telegram.relay.answer_rejected",
                    "Telegram answer rejected"
                );
                self.say(&format(&[text(reason)]))
            }
            Err(_) => self.say(CLOSED),
        }
    }
}

fn question_parts(question: &Value, index: usize, total: usize) -> Vec<Part> {
    let filled = |value: &Value| !matches!(value.as_str(), None | Some(""));
    let mut parts = Vec::new();
    if total > 1 {
        parts.push(fixed(format!("\n<i>Question {} of {total}</i>", index + 1)));
    }
    parts.push(fixed("\n\n"));
    if filled(&question["header"]) {
        parts.extend([
            fixed("<b>"),
            text(string(&question["header"])),
            fixed("</b>\n"),
        ]);
    }
    parts.extend([text(string(&question["question"])), fixed("\n")]);
    for (option_index, option) in options(question).iter().enumerate() {
        if option_index == MAX_LISTED_OPTIONS {
            parts.push(fixed(CUT_NOTE));
            break;
        }
        parts.extend([
            fixed("\n• <b>"),
            text(string(&option["label"])),
            fixed("</b>"),
        ]);
        if filled(&option["description"]) {
            parts.extend([fixed(": "), text(string(&option["description"]))]);
        }
    }
    if is_multi(question) {
        parts.push(fixed("\n\n<i>Select all that apply, then tap Done.</i>"));
    }
    parts
}

fn keyboard(sent: &Sent, ask: &SessionAsk, index: usize) -> Value {
    let question = &ask.questions[index];
    let multi = is_multi(question);
    let picked = sent.picks.get(&index);
    let short = &sent.short_id;
    let mut rows: Vec<Value> = options(question)
        .iter()
        .enumerate()
        .map(|(option_index, option)| {
            let label: String = string(&option["label"])
                .chars()
                .take(MAX_BUTTON_CHARS)
                .collect();
            let (action, mark) = match (
                multi,
                picked.is_some_and(|picked| picked.contains(&option_index)),
            ) {
                (false, _) => ("s", ""),
                (true, true) => ("t", "[x] "),
                (true, false) => ("t", "[ ] "),
            };
            json!([{
                "text": format!("{mark}{label}"),
                "callback_data": format!("{action}:{short}:{index}:{option_index}"),
            }])
        })
        .collect();
    let mut last = vec![json!({"text": "Other", "callback_data": format!("o:{short}:{index}:0")})];
    if multi {
        last.push(json!({"text": "Done", "callback_data": format!("d:{short}:{index}:0")}));
    }
    rows.push(Value::Array(last));
    json!({"inline_keyboard": rows})
}

fn picked_labels(sent: &Sent, question: &Value, index: usize) -> Vec<String> {
    let picked = sent.picks.get(&index);
    options(question)
        .iter()
        .enumerate()
        .filter(|(option, _)| picked.is_some_and(|picked| picked.contains(option)))
        .map(|(_, option)| string(&option["label"]))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::super::bot::fake::{Api, Reply, TOKEN, refused};
    use super::*;
    use crate::runner::test_support::{capture_logs, events_named};
    use crate::scheduling::hub::Hub;
    use crate::scheduling::session_asks::REPLY_NOTIFY_DELAY_S;

    const USER: i64 = 4242;
    const QUESTION: &str = "Which database?";
    const SECOND: &str = "Which cache?";

    fn single() -> Value {
        json!({"header": "DB", "question": QUESTION, "multiSelect": false, "options": [
            {"label": "Postgres", "description": "Relational"},
            {"label": "SQLite", "description": "Embedded"},
        ]})
    }

    fn multi() -> Value {
        json!({"header": "Cache", "question": SECOND, "multiSelect": true, "options": [
            {"label": "Redis", "description": "In memory"},
            {"label": "Memcached", "description": "Simple"},
            {"label": "None", "description": "No cache"},
        ]})
    }

    struct Harness {
        api: Api,
        registry: Arc<SessionAskRegistry>,
        relay: TelegramRelay,
        now: Arc<Mutex<f64>>,
        delays: Arc<Mutex<Vec<f64>>>,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.relay.stop.set();
        }
    }

    fn harness_with(script: Vec<Option<Reply>>) -> Harness {
        let api = Api::start();
        api.script("getUpdates", script);
        let now = Arc::new(Mutex::new(1000.0));
        let clock = now.clone();
        let registry = SessionAskRegistry::with_clock(
            Hub::new(),
            600,
            Arc::new(move || *clock.lock().unwrap()),
        );
        let stop = Arc::new(Stop::default());
        let client = TelegramBotClient::with_base_url(TOKEN, &api.base_url, stop.clone()).unwrap();
        let relay = TelegramRelay::new(registry.clone(), Arc::new(client), stop, USER);
        let delays = Arc::new(Mutex::new(Vec::new()));
        let seen = delays.clone();
        if let Some(worker) = locked(&relay.idle).as_mut() {
            worker.poll_timeout_s = 1;
            worker.sleep = Box::new(move |delay| {
                seen.lock().unwrap().push(delay);
                false
            });
        }
        relay.begin();
        Harness {
            api,
            registry,
            relay,
            now,
            delays,
        }
    }

    fn harness() -> Harness {
        harness_with(Vec::new())
    }

    fn eventually(check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(Instant::now() < deadline, "condition not reached in time");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    impl Harness {
        fn question(&self, questions: Vec<Value>) -> SessionAsk {
            let ask = self.registry.create_question("s1", "/work/proj", questions);
            self.deliver_due();
            ask
        }

        fn reply(&self, session: &str, message: &str) -> SessionAsk {
            self.registry
                .create_reply(session, "/work/proj", message, None)
        }

        fn permission(&self, preview: &str) -> SessionAsk {
            let ask = self.registry.create_permission(
                "s1",
                "/work/project",
                "request-1",
                "Bash <tool>",
                "Run & inspect",
                preview,
            );
            self.deliver_due();
            ask
        }

        fn deliver_due(&self) {
            for ask in self.registry.sweep().1 {
                self.relay.on_due(&ask);
            }
        }

        /// Move the clock in steps that are shorter than the lease, and renew the lease of each open ask.
        async fn advance(&self, seconds: f64) {
            let mut left = seconds;
            while left > 0.0 {
                let step = left.min(30.0);
                *self.now.lock().unwrap() += step;
                left -= step;
                for ask in self.registry.open_asks() {
                    self.registry.wait(&ask.id, 0.0).await.unwrap();
                }
                self.deliver_due();
            }
        }

        fn state(&self, ask: &SessionAsk) -> SessionAskState {
            self.registry.get(&ask.id).unwrap().state
        }

        fn answered(&self, ask: &SessionAsk) -> SessionAsk {
            eventually(|| self.state(ask) == SessionAskState::Answered);
            self.registry.get(&ask.id).unwrap()
        }

        fn sent(&self, count: usize) -> Vec<Value> {
            eventually(|| self.api.of("sendMessage").len() >= count);
            self.api.of("sendMessage")
        }

        fn edits(&self, count: usize) -> Vec<Value> {
            eventually(|| self.api.of("editMessageText").len() >= count);
            self.api.of("editMessageText")
        }

        fn tap(&self, data: &str, message_id: i64) {
            self.tap_as(data, message_id, USER, USER, "private");
        }

        fn tap_as(&self, data: &str, message_id: i64, user: i64, chat: i64, kind: &str) {
            self.api.push(json!({"callback_query": {
                "id": "cb", "from": {"id": user}, "data": data,
                "message": {"message_id": message_id, "chat": {"id": chat, "type": kind}},
            }}));
        }

        fn message(&self, text: &str, reply_to: Option<i64>, user: i64, kind: &str) {
            let mut body = json!({"message_id": 1, "from": {"id": user}, "chat": {"id": user, "type": kind}, "text": text});
            if let Some(target) = reply_to {
                body["reply_to_message"] = json!({"message_id": target});
            }
            self.api.push(json!({"message": body}));
        }

        /// Wait until the relay has read every pushed update.
        fn settled(&self) {
            let polls = self.api.of("getUpdates").len();
            eventually(|| self.api.of("getUpdates").len() >= polls + 3);
        }

        fn notices(&self) -> Vec<String> {
            let calls = self.api.of("answerCallbackQuery");
            calls.iter().map(|call| string(&call["text"])).collect()
        }
    }

    fn buttons(message: &Value) -> Vec<(String, String)> {
        let rows = message["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap();
        rows.iter()
            .flat_map(|row| row.as_array().unwrap())
            .map(|button| (string(&button["text"]), string(&button["callback_data"])))
            .collect()
    }

    fn labels(message: &Value) -> Vec<String> {
        buttons(message)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    fn short(ask: &SessionAsk) -> &str {
        &ask.id[..8]
    }

    fn answers(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_single_choice_tap_answers_the_ask() {
        let h = harness();
        let ask = h.question(vec![single()]);
        let sent = h.sent(1).remove(0);
        let text = sent["text"].as_str().unwrap();
        assert!(text.contains(QUESTION) && text.contains("• <b>Postgres</b>: Relational"));
        assert_eq!(sent["parse_mode"], "HTML");
        let id = short(&ask);
        let expected = [
            ("Postgres".to_owned(), format!("s:{id}:0:0")),
            ("SQLite".to_owned(), format!("s:{id}:0:1")),
            ("Other".to_owned(), format!("o:{id}:0:0")),
        ];
        assert_eq!(buttons(&sent), expected);
        h.tap(&format!("s:{id}:0:1"), 101);
        let done = h.answered(&ask);
        assert_eq!(
            (done.answers, done.source),
            (
                answers(&[(QUESTION, "SQLite")]),
                Some(AnswerSource::Telegram)
            )
        );
        let edit = h.edits(1).remove(0);
        assert_eq!(edit["text"], "✅ Answered in Telegram: <b>SQLite</b>");
        assert_eq!(
            (&edit["parse_mode"], &edit["reply_markup"]),
            (&json!("HTML"), &json!({"inline_keyboard": []}))
        );
        assert_eq!(h.notices(), ["Saved"]);
    }

    #[test]
    fn multi_choice_toggles_redraw_and_done_commits() {
        let h = harness();
        let ask = h.question(vec![multi()]);
        assert_eq!(
            labels(&h.sent(1)[0]),
            ["[ ] Redis", "[ ] Memcached", "[ ] None", "Other", "Done"]
        );
        let id = short(&ask);
        h.tap(&format!("d:{id}:0:0"), 101);
        eventually(|| h.notices() == ["Select an option first."]);
        for option in [2, 0, 2] {
            h.tap(&format!("t:{id}:0:{option}"), 101);
        }
        eventually(|| h.api.of("editMessageReplyMarkup").len() == 3);
        let last = h.api.of("editMessageReplyMarkup").pop().unwrap();
        assert_eq!(
            labels(&last),
            ["[x] Redis", "[ ] Memcached", "[ ] None", "Other", "Done"]
        );
        assert_eq!(h.state(&ask), SessionAskState::Open);
        h.tap(&format!("d:{id}:0:0"), 101);
        assert_eq!(h.answered(&ask).answers, answers(&[(SECOND, "Redis")]));
    }

    #[test]
    fn other_takes_a_text_reply_and_joins_the_selection() {
        let h = harness();
        let ask = h.question(vec![multi()]);
        h.sent(1);
        let id = short(&ask);
        h.message("plain text", None, USER, "private");
        h.message("wrong target", Some(555), USER, "private");
        h.tap(&format!("t:{id}:0:1"), 101);
        h.tap(&format!("o:{id}:0:0"), 101);
        assert_eq!(h.sent(2)[1]["reply_markup"], json!({"force_reply": true}));
        assert_eq!(h.state(&ask), SessionAskState::Open);
        h.message(" ", Some(102), USER, "private");
        assert_eq!(h.sent(3)[2]["text"], "Send 1 to 8192 characters.");
        h.message("Valkey", Some(102), USER, "private");
        assert_eq!(
            h.answered(&ask).answers,
            answers(&[(SECOND, "Memcached, Valkey")])
        );
        // The close edit skips the prompt.
        h.settled();
        let edited: Vec<Value> = h
            .edits(1)
            .iter()
            .map(|edit| edit["message_id"].clone())
            .collect();
        assert_eq!(edited, [json!(101)]);
    }

    #[test]
    fn two_questions_commit_once_after_both() {
        let h = harness();
        let ask = h.question(vec![single(), multi()]);
        assert!(
            h.sent(2)[1]["text"]
                .as_str()
                .unwrap()
                .contains("<i>Question 2 of 2</i>")
        );
        let id = short(&ask);
        h.tap(&format!("s:{id}:0:0"), 101);
        eventually(|| h.notices().len() == 1);
        assert_eq!(h.state(&ask), SessionAskState::Open);
        h.tap(&format!("s:{id}:0:1"), 101);
        eventually(|| h.notices() == ["Saved", "Already answered"]);
        for data in ["t:0", "t:1", "d:0"] {
            let (action, option) = data.split_once(':').unwrap();
            h.tap(&format!("{action}:{id}:1:{option}"), 102);
        }
        assert_eq!(
            h.answered(&ask).answers,
            answers(&[(QUESTION, "Postgres"), (SECOND, "Redis, Memcached")])
        );
        assert_eq!(h.edits(2).len(), 2);
    }

    #[tokio::test]
    async fn a_reply_request_waits_120_seconds_and_takes_a_text_reply() {
        let h = harness();
        let ask = h.reply("s1", "Should I continue?");
        h.advance(REPLY_NOTIFY_DELAY_S - 1.0).await;
        h.settled();
        assert!(h.api.of("sendMessage").is_empty());
        h.advance(1.0).await;
        let sent = h.sent(2);
        assert!(
            sent[0]["text"]
                .as_str()
                .unwrap()
                .contains("Should I continue?")
        );
        assert_eq!(sent[0].get("reply_markup"), None);
        assert_eq!(sent[1]["reply_markup"]["force_reply"], true);
        h.message("Yes, go on", Some(102), USER, "private");
        let done = h.answered(&ask);
        assert_eq!(
            (done.reply.as_str(), done.source),
            ("Yes, go on", Some(AnswerSource::Telegram))
        );
        let edits = h.edits(1);
        assert_eq!(
            (&edits[0]["text"], &edits[0]["message_id"]),
            (&json!("✅ Replied"), &json!(101))
        );
    }

    #[tokio::test]
    async fn closed_messages_name_the_reason() {
        let h = harness();
        let ask = h.question(vec![single()]);
        h.sent(1);
        h.registry
            .answer(
                &ask.id,
                &answers(&[(QUESTION, "Postgres")]),
                AnswerSource::Dashboard,
            )
            .unwrap();
        assert_eq!(
            h.edits(1)[0]["text"],
            "✅ Answered in dashboard: <b>Postgres</b>"
        );
        h.question(vec![single()]);
        h.sent(2);
        *h.now.lock().unwrap() += 61.0;
        h.registry.sweep();
        assert_eq!(h.edits(2)[1]["text"], "🚫 Closed");
        h.question(vec![single()]);
        h.sent(3);
        *h.now.lock().unwrap() += 601.0;
        h.registry.sweep();
        assert_eq!(h.edits(3)[2]["text"], "⏰ Expired, answer in terminal");

        let first = h.reply("a", "m");
        h.reply("b", "m");
        h.reply("c", "m");
        h.advance(REPLY_NOTIFY_DELAY_S).await;
        h.sent(9);
        h.registry
            .send_reply(&first.id, "ok", AnswerSource::Dashboard)
            .unwrap();
        h.registry.close_session("b", None);
        h.reply("c", "m");
        let texts: Vec<Value> = h.edits(6)[3..]
            .iter()
            .map(|edit| edit["text"].clone())
            .collect();
        assert_eq!(
            texts,
            [
                "✅ Replied in dashboard",
                "⌨️ Answered in terminal",
                "🚫 Closed"
            ]
        );
    }

    #[test]
    fn a_tap_on_a_closed_or_unknown_ask_removes_the_buttons() {
        let h = harness();
        let ask = h.question(vec![single()]);
        h.sent(1);
        h.registry
            .answer(
                &ask.id,
                &answers(&[(QUESTION, "Postgres")]),
                AnswerSource::Dashboard,
            )
            .unwrap();
        h.tap(&format!("s:{}:0:1", short(&ask)), 101);
        h.tap("s:deadbeef:0:0", 777);
        eventually(|| h.api.of("editMessageReplyMarkup").len() == 2);
        assert_eq!(h.notices(), ["Closed", "Closed"]);
        assert_eq!(h.answered(&ask).answers, answers(&[(QUESTION, "Postgres")]));
    }

    #[test]
    fn updates_of_another_user_or_a_group_are_ignored() {
        let h = harness();
        let ask = h.question(vec![single()]);
        h.sent(1);
        let data = format!("s:{}:0:0", short(&ask));
        h.tap_as(&data, 101, 9999, 9999, "private");
        h.tap_as(&data, 101, USER, 9999, "private");
        h.tap_as(&data, 101, USER, USER, "group");
        h.message("hijack", Some(101), 9999, "private");
        h.message("group", Some(101), USER, "supergroup");
        h.settled();
        assert_eq!(h.state(&ask), SessionAskState::Open);
        assert!(h.notices().is_empty());
        assert_eq!(h.api.of("sendMessage").len(), 1);
    }

    #[test]
    fn long_text_is_cut_and_callback_data_stays_short() {
        let h = harness();
        let mut long = single();
        long["question"] = json!("Q".repeat(6000));
        h.question(vec![long]);
        let text = string(&h.sent(1)[0]["text"]);
        assert!(chars(&text) <= MAX_MESSAGE_CHARS && text.ends_with(CUT_NOTE));
        let options: Vec<Value> = (0..30)
            .map(|index| json!({"label": format!("Option {index} {}", "x".repeat(200)), "description": "d"}))
            .collect();
        h.question(vec![
            json!({"question": "Pick", "multiSelect": true, "options": options}),
        ]);
        let sent = buttons(&h.sent(2)[1]);
        assert_eq!(sent.len(), 32);
        assert!(
            sent.iter()
                .all(|(label, data)| data.len() <= 64 && chars(label) <= 64)
        );
    }

    #[test]
    fn session_text_is_escaped_and_every_tag_is_closed() {
        let value = "<b><script>&\"";
        let escaped = "&lt;b&gt;&lt;script&gt;&amp;\"";
        let question = json!({"header": value, "question": value, "options": [{"label": value, "description": value}]});
        let shown = format(&question_parts(&question, 0, 1));
        assert_eq!(shown.matches(escaped).count(), 4);
        let cut = format(&[fixed("<b>"), text("<&".repeat(5000)), fixed("</b>")]);
        assert!(chars(&cut) <= MAX_MESSAGE_CHARS);
        assert!(cut.starts_with("<b>&lt;&amp;") && cut.ends_with(&format!("</b>{CUT_NOTE}")));
        assert_eq!(cut.matches('<').count(), 2);
    }

    #[test]
    fn a_rate_limited_message_is_sent_again_and_a_dropped_one_is_not() {
        let h = harness();
        h.api.script("sendMessage", vec![refused(429, 0)]);
        h.question(vec![single()]);
        h.sent(2);
        h.settled();
        assert_eq!(h.api.of("sendMessage").len(), 2);
        h.api.script("sendMessage", vec![Some(Reply::Drop)]);
        h.question(vec![single()]);
        h.sent(3);
        h.settled();
        assert_eq!(h.api.of("sendMessage").len(), 3);
    }

    #[test]
    fn a_fatal_poll_error_stops_the_relay() {
        for status in [401, 403, 409] {
            let h = harness_with(vec![refused(status, 0)]);
            eventually(|| !h.relay.running());
            assert!(h.relay.stop.is_set());
            let polls = h.api.of("getUpdates").len();
            h.question(vec![single()]);
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(h.api.of("getUpdates").len(), polls);
            assert!(h.api.of("sendMessage").is_empty());
        }
    }

    #[test]
    fn the_worker_logs_a_fatal_error_once_and_no_secret() {
        let api = Api::start();
        api.script("getUpdates", vec![refused(401, 0)]);
        let stop = Arc::new(Stop::default());
        let client = TelegramBotClient::with_base_url(TOKEN, &api.base_url, stop.clone()).unwrap();
        let relay = TelegramRelay::new(
            SessionAskRegistry::new(Hub::new(), 600),
            Arc::new(client),
            stop,
            USER,
        );
        let mut worker = locked(&relay.idle).take().unwrap();
        let (_guard, events) = capture_logs();
        worker.run();
        worker.guard(|_| panic!("one bad update"));
        let stopped = events_named(&events, "telegram.relay.stopped");
        assert_eq!(stopped.len(), 1);
        assert_eq!(
            stopped[0].field("message"),
            "Telegram relay stopped (HTTP 401)"
        );
        assert_eq!(events_named(&events, "telegram.relay.work_failed").len(), 1);
        let dump = format!("{:?}", events.lock().unwrap());
        assert!(!dump.contains(TOKEN) && !dump.contains(&api.base_url));
    }

    #[test]
    fn network_errors_back_off_to_30_seconds_and_a_good_poll_resets_the_delay() {
        let mut script = vec![Some(Reply::Drop); 7];
        script.extend([None, Some(Reply::Drop)]);
        let h = harness_with(script);
        eventually(|| h.delays.lock().unwrap().len() == 8);
        assert_eq!(
            *h.delays.lock().unwrap(),
            [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 1.0]
        );
        let ask = h.question(vec![single()]);
        h.sent(1);
        h.tap(&format!("s:{}:0:0", short(&ask)), 101);
        h.answered(&ask);
    }

    #[tokio::test]
    async fn stop_ends_the_thread_and_ignores_later_work() {
        let h = harness();
        h.settled();
        assert!(h.relay.running());
        SessionAskRelay::stop(&h.relay).await;
        assert!(!h.relay.running());
        let polls = h.api.of("getUpdates").len();
        h.question(vec![single()]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(h.api.of("sendMessage").is_empty());
        assert_eq!(h.api.of("getUpdates").len(), polls);
    }

    #[test]
    fn a_permission_shows_escaped_text_and_takes_one_verdict() {
        for verdict in ["allow", "deny"] {
            let h = harness();
            let ask = h.permission("<script>& dangerous");
            let sent = h.sent(1).remove(0);
            let text = sent["text"].as_str().unwrap();
            for part in [
                "Bash &lt;tool&gt;",
                "Run &amp; inspect",
                "&lt;script&gt;&amp; dangerous",
            ] {
                assert!(text.contains(part), "{part}");
            }
            let id = short(&ask);
            let expected = [
                ("Allow".to_owned(), format!("p:{id}:allow:0")),
                ("Deny".to_owned(), format!("p:{id}:deny:0")),
            ];
            assert_eq!(buttons(&sent), expected);
            h.tap(&format!("p:{id}:maybe:0"), 101);
            h.tap(&format!("p:{id}:{verdict}:0"), 999);
            h.tap(&format!("p:{id}:{verdict}:0"), 101);
            assert_eq!(h.answered(&ask).verdict.as_deref(), Some(verdict));
            assert_eq!(
                h.edits(1)[0]["text"],
                format!("✅ Permission {verdict} in Telegram")
            );
            assert_eq!(h.notices(), ["Invalid", "Invalid", "Saved"]);
        }
    }

    #[test]
    fn an_expired_permission_rejects_a_late_tap_and_a_long_preview_is_cut() {
        let h = harness();
        let ask = h.permission(&"<&".repeat(5000));
        let text = string(&h.sent(1)[0]["text"]);
        assert!(chars(&text) <= MAX_MESSAGE_CHARS);
        assert!(text.contains("&lt;&amp;") && text.contains("[Text cut."));
        *h.now.lock().unwrap() += 601.0;
        h.registry.sweep();
        h.tap(&format!("p:{}:allow:0", short(&ask)), 101);
        eventually(|| h.notices() == ["Closed"]);
        assert_eq!(h.edits(1)[0]["text"], "⏰ Expired");
    }

    #[test]
    fn the_relay_needs_a_token_and_a_user() {
        let (_guard, events) = capture_logs();
        assert!(relay_factory(None, None).unwrap().is_none());
        assert!(relay_factory(Some(" "), None).unwrap().is_none());
        assert!(relay_factory(Some(TOKEN), None).unwrap().is_none());
        assert!(relay_factory(None, Some(USER)).unwrap().is_none());
        let warnings = events_named(&events, "telegram.relay.disabled");
        let messages: Vec<&str> = warnings
            .iter()
            .map(|warning| warning.field("message"))
            .collect();
        assert_eq!(
            messages,
            [
                "Telegram bot is off because [telegram] user_id is missing",
                "Telegram bot is off because REFRACT_TELEGRAM_BOT_TOKEN is missing",
            ]
        );
        assert!(relay_factory(Some(TOKEN), Some(USER)).unwrap().is_some());
    }
}
