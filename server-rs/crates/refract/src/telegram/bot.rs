//! Port of `server/src/refract/telegram/bot.py`: the client of the Telegram Bot API.

use std::fmt;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

pub const DEFAULT_API_BASE_URL: &str = "https://api.telegram.org";
/// Selects another Bot API server, for example a fake one in a test.
pub const API_BASE_URL_ENV: &str = "REFRACT_TELEGRAM_API_BASE_URL";
pub const ALLOWED_UPDATES: [&str; 2] = ["message", "callback_query"];
const DEFAULT_TIMEOUT_S: u64 = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ATTEMPTS: u32 = 3;
const DEFAULT_RETRY_AFTER_S: f64 = 1.0;
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

/// What a failed request means for the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// HTTP 401: Telegram rejects the token.
    Unauthorized,
    /// HTTP 403: Telegram rejects delivery.
    Forbidden,
    /// HTTP 409: another poller uses the same token.
    Conflict,
    Other,
}

/// A failed Bot API request. No field holds the token or the base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelegramBotError {
    pub kind: ErrorKind,
    pub method: &'static str,
    pub status_code: Option<i64>,
    pub description: String,
    message: String,
}

impl TelegramBotError {
    fn new(method: &'static str, status_code: Option<i64>, message: String) -> Self {
        Self {
            kind: ErrorKind::Other,
            method,
            status_code,
            description: String::new(),
            message,
        }
    }

    /// True when the relay must stop.
    pub fn is_fatal(&self) -> bool {
        self.kind != ErrorKind::Other
    }
}

impl fmt::Display for TelegramBotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TelegramBotError {}

/// A status code as Python prints it.
pub(super) fn shown(status: Option<i64>) -> String {
    status.map_or_else(|| "None".to_owned(), |status| status.to_string())
}

/// A stop request that wakes each wait. It ports `threading.Event`.
#[derive(Default)]
pub struct Stop {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    fn state(&self) -> MutexGuard<'_, bool> {
        self.set.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self) {
        *self.state() = true;
        self.changed.notify_all();
    }

    pub fn is_set(&self) -> bool {
        *self.state()
    }

    /// Wait `seconds`. It returns true when the stop request ended the wait.
    pub fn wait(&self, seconds: f64) -> bool {
        let limit = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX);
        let started = Instant::now();
        let mut set = self.state();
        while !*set {
            let Some(left) = limit.checked_sub(started.elapsed()) else {
                return false;
            };
            if left.is_zero() {
                return false;
            }
            // A bounded step keeps the deadline of a very long wait inside the range of the clock.
            set = self
                .changed
                .wait_timeout(set, left.min(Duration::from_secs(3600)))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// Why a request got no HTTP reply. It carries no text of the transport, which could name the URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendError {
    /// The connection failed before the request was sent.
    Connect,
    Timeout,
    Broken,
}

impl SendError {
    fn name(self) -> &'static str {
        match self {
            SendError::Connect => "ConnectError",
            SendError::Timeout => "TimeoutError",
            SendError::Broken => "ConnectionError",
        }
    }
}

/// Sends one POST request with a JSON body and returns the status and the capped body.
type PostJson =
    Arc<dyn Fn(&str, Vec<u8>, Duration) -> Result<(u16, Vec<u8>), SendError> + Send + Sync>;
type Wait = Arc<dyn Fn(f64) -> bool + Send + Sync>;

/// The HTTP client of the process. The first request builds it, and nothing drops it: a blocking client panics when an
/// async task drops it.
fn http() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

fn sender() -> PostJson {
    Arc::new(move |url, body, timeout| {
        let failed = |error: reqwest::Error| {
            if error.is_connect() {
                SendError::Connect
            } else if error.is_timeout() {
                SendError::Timeout
            } else {
                SendError::Broken
            }
        };
        let response = http()
            .ok_or(SendError::Broken)?
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body)
            .timeout(CONNECT_TIMEOUT + timeout)
            .send()
            .map_err(failed)?;
        let status = response.status().as_u16();
        let mut raw = Vec::new();
        match response.take(MAX_RESPONSE_BYTES).read_to_end(&mut raw) {
            Ok(_) => Ok((status, raw)),
            // The status alone decides the error of a refused request.
            Err(_) if !(200..300).contains(&status) => Ok((status, Vec::new())),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(SendError::Timeout),
            Err(_) => Err(SendError::Broken),
        }
    })
}

fn valid_base_url(base_url: &str) -> Result<String, String> {
    let cleaned = base_url.trim();
    let plain = !cleaned.is_empty()
        && !cleaned.contains(|c: char| c.is_whitespace() || c == '?' || c == '#');
    let parsed = reqwest::Url::parse(cleaned).ok();
    if plain
        && parsed.is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|h| !h.is_empty())
        })
    {
        return Ok(cleaned.trim_end_matches('/').to_owned());
    }
    Err("Telegram API base URL must use http or https with a host".to_owned())
}

fn retry_after(payload: Option<&Map<String, Value>>) -> f64 {
    payload
        .and_then(|payload| payload.get("parameters")?.get("retry_after")?.as_f64())
        .filter(|seconds| *seconds >= 0.0)
        .unwrap_or(DEFAULT_RETRY_AFTER_S)
}

/// The client of one bot. It retries HTTP 429 and, except for `sendMessage`, one connection failure before sending.
/// Each call blocks.
pub struct TelegramBotClient {
    token: String,
    base_url: String,
    send: PostJson,
    wait: Wait,
}

impl fmt::Debug for TelegramBotClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TelegramBotClient(<redacted>)")
    }
}

impl TelegramBotClient {
    /// A client of the server that `REFRACT_TELEGRAM_API_BASE_URL` names, or of the Telegram server.
    pub fn new(token: &str, stop: Arc<Stop>) -> Result<Self, String> {
        let base_url = std::env::var(API_BASE_URL_ENV).unwrap_or_default();
        let base_url = match base_url.trim() {
            "" => DEFAULT_API_BASE_URL,
            chosen => chosen,
        };
        Self::with_base_url(token, base_url, stop)
    }

    /// A client of the server at `base_url`. `stop` wakes its rate-limit waits.
    pub fn with_base_url(token: &str, base_url: &str, stop: Arc<Stop>) -> Result<Self, String> {
        let token = token.trim();
        if token.is_empty() {
            return Err("Telegram bot token must not be empty".to_owned());
        }
        Ok(Self {
            token: token.to_owned(),
            base_url: valid_base_url(base_url)?,
            send: sender(),
            wait: Arc::new(move |seconds| stop.wait(seconds)),
        })
    }

    /// Send text with optional formatting.
    pub fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        reply_markup: Option<Value>,
        parse_mode: Option<&str>,
    ) -> Result<Value, TelegramBotError> {
        let mut payload = json!({"chat_id": chat_id, "text": text});
        if let Some(markup) = reply_markup {
            payload["reply_markup"] = markup;
        }
        if let Some(mode) = parse_mode {
            payload["parse_mode"] = json!(mode);
        }
        self.post("sendMessage", &payload, DEFAULT_TIMEOUT_S)
    }

    /// Replace the text. Without `reply_markup`, the inline keyboard is removed.
    pub fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        reply_markup: Option<Value>,
        parse_mode: Option<&str>,
    ) -> Result<Value, TelegramBotError> {
        let markup = reply_markup.unwrap_or_else(|| json!({"inline_keyboard": []}));
        let mut payload = json!({
            "chat_id": chat_id, "message_id": message_id, "text": text, "reply_markup": markup,
        });
        if let Some(mode) = parse_mode {
            payload["parse_mode"] = json!(mode);
        }
        self.post("editMessageText", &payload, DEFAULT_TIMEOUT_S)
    }

    /// Replace the inline keyboard. Without `reply_markup`, the keyboard is removed.
    pub fn edit_message_reply_markup(
        &self,
        chat_id: i64,
        message_id: i64,
        reply_markup: Option<Value>,
    ) -> Result<Value, TelegramBotError> {
        let markup = reply_markup.unwrap_or_else(|| json!({"inline_keyboard": []}));
        let payload = json!({"chat_id": chat_id, "message_id": message_id, "reply_markup": markup});
        self.post("editMessageReplyMarkup", &payload, DEFAULT_TIMEOUT_S)
    }

    pub fn answer_callback_query(
        &self,
        query_id: &str,
        text: &str,
    ) -> Result<Value, TelegramBotError> {
        let mut payload = json!({"callback_query_id": query_id});
        if !text.is_empty() {
            payload["text"] = json!(text);
        }
        self.post("answerCallbackQuery", &payload, DEFAULT_TIMEOUT_S)
    }

    /// Long-poll for updates for `timeout` seconds. The HTTP timeout is longer than the poll.
    pub fn get_updates(
        &self,
        offset: Option<i64>,
        timeout: u64,
    ) -> Result<Vec<Value>, TelegramBotError> {
        let mut payload = json!({"timeout": timeout, "allowed_updates": ALLOWED_UPDATES});
        if let Some(offset) = offset {
            payload["offset"] = json!(offset);
        }
        let mut reply = self.post("getUpdates", &payload, DEFAULT_TIMEOUT_S + timeout)?;
        Ok(match reply["result"].take() {
            Value::Array(items) => items.into_iter().filter(Value::is_object).collect(),
            _ => Vec::new(),
        })
    }

    fn scrub(&self, text: &str) -> String {
        text.replace(&self.token, "[REDACTED]")
            .replace(&self.base_url, "[REDACTED]")
    }

    fn error(
        &self,
        method: &'static str,
        status: Option<i64>,
        payload: Option<&Map<String, Value>>,
    ) -> TelegramBotError {
        let kind = match status {
            Some(401) => ErrorKind::Unauthorized,
            Some(403) => ErrorKind::Forbidden,
            Some(409) => ErrorKind::Conflict,
            _ => ErrorKind::Other,
        };
        if kind == ErrorKind::Other {
            tracing::error!(
                event = "telegram.bot.api_error",
                method,
                status_code = status,
                "Telegram Bot API {method} failed (code={})",
                shown(status)
            );
        }
        let description = payload
            .and_then(|payload| payload.get("description")?.as_str())
            .map(|text| self.scrub(text))
            .unwrap_or_default();
        TelegramBotError {
            kind,
            description,
            ..TelegramBotError::new(
                method,
                status,
                format!("Telegram Bot API {method} failed (HTTP {})", shown(status)),
            )
        }
    }

    fn post(
        &self,
        method: &'static str,
        payload: &Value,
        timeout_s: u64,
    ) -> Result<Value, TelegramBotError> {
        let url = format!("{}/bot{}/{method}", self.base_url, self.token);
        let body = payload.to_string().into_bytes();
        let mut connect_retried = false;
        let mut rate_limit_attempts = 0;
        let (status, raw) = loop {
            let (status, raw) =
                match (self.send)(&url, body.clone(), Duration::from_secs(timeout_s)) {
                    Ok(reply) => reply,
                    Err(error) => {
                        let name = error.name();
                        tracing::warn!(
                            event = "telegram.bot.network_failed",
                            method,
                            error_kind = name,
                            "Telegram Bot API {method} network error ({name})"
                        );
                        if error == SendError::Connect
                            && method != "sendMessage"
                            && !connect_retried
                        {
                            connect_retried = true;
                            continue;
                        }
                        let message = format!("Telegram Bot API {method} network error ({name})");
                        return Err(TelegramBotError::new(method, None, message));
                    }
                };
            if status != 429 {
                break (status, raw);
            }
            let error = object(&raw);
            let refused = || Err(self.error(method, Some(429), error.as_ref()));
            rate_limit_attempts += 1;
            if rate_limit_attempts >= MAX_ATTEMPTS {
                tracing::error!(
                    event = "telegram.bot.rate_limit_exhausted",
                    method,
                    "Telegram Bot API {method} rate limited after {MAX_ATTEMPTS} attempts"
                );
                return refused();
            }
            let wait_s = retry_after(error.as_ref());
            tracing::warn!(
                event = "telegram.bot.rate_limited",
                method,
                retry_after_s = wait_s,
                "Telegram Bot API {method} rate limited; waiting {wait_s:.1}s"
            );
            if (self.wait)(wait_s) {
                return refused();
            }
        };
        let parsed = object(&raw);
        match status {
            200..=299 => {}
            301 | 302 | 303 | 307 | 308 => {
                tracing::error!(
                    event = "telegram.bot.redirect_refused",
                    method,
                    status_code = status,
                    "Telegram Bot API {method} refused redirect (HTTP {status})"
                );
                let message = format!("Telegram Bot API {method} refused redirect (HTTP {status})");
                return Err(TelegramBotError::new(
                    method,
                    Some(i64::from(status)),
                    message,
                ));
            }
            _ => return Err(self.error(method, Some(i64::from(status)), parsed.as_ref())),
        }
        let Some(parsed) = parsed else {
            let message = format!("Telegram Bot API {method} returned invalid JSON");
            return Err(TelegramBotError::new(method, None, message));
        };
        if parsed.get("ok") == Some(&Value::Bool(true)) {
            return Ok(Value::Object(parsed));
        }
        let code = parsed.get("error_code").and_then(Value::as_i64);
        Err(self.error(method, code, Some(&parsed)))
    }
}

fn object(raw: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_str(&String::from_utf8_lossy(raw)).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// A fake Bot API server for the tests of this package.
#[cfg(test)]
pub(super) mod fake {
    use std::collections::{HashMap, VecDeque};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    pub(crate) const TOKEN: &str = "123456:TEST-TOKEN";

    /// How the server answers one request.
    #[derive(Clone)]
    pub(crate) enum Reply {
        /// The status, the body, and the extra header lines.
        Http(u16, String, String),
        /// Close the connection without a reply.
        Drop,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Call {
        pub path: String,
        pub head: String,
        pub body: Value,
    }

    impl Call {
        pub fn method(&self) -> &str {
            self.path.rsplit('/').next().unwrap()
        }
    }

    #[derive(Default)]
    pub(crate) struct State {
        pub calls: Vec<Call>,
        pub updates: Vec<Value>,
        pub next_update_id: i64,
        pub sent: i64,
        /// The replies of a method that come before its normal reply.
        pub script: HashMap<&'static str, VecDeque<Option<Reply>>>,
    }

    /// A server that keeps updates, numbers messages from 101, and records each call.
    #[derive(Clone)]
    pub(crate) struct Api {
        pub base_url: String,
        pub state: Arc<Mutex<State>>,
    }

    impl Api {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let api = Self {
                base_url: format!("http://{}", listener.local_addr().unwrap()),
                state: Arc::default(),
            };
            let server = api.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let api = server.clone();
                    std::thread::spawn(move || api.connection(stream.unwrap()));
                }
            });
            api
        }

        pub fn script(&self, method: &'static str, replies: Vec<Option<Reply>>) {
            self.state
                .lock()
                .unwrap()
                .script
                .insert(method, replies.into());
        }

        pub fn of(&self, method: &str) -> Vec<Value> {
            let state = self.state.lock().unwrap();
            let calls = state.calls.iter().filter(|call| call.method() == method);
            calls.map(|call| call.body.clone()).collect()
        }

        pub fn push(&self, mut update: Value) {
            let mut state = self.state.lock().unwrap();
            state.next_update_id += 1;
            update["update_id"] = json!(state.next_update_id);
            state.updates.push(update);
        }

        fn connection(&self, stream: TcpStream) {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut stream = stream;
            loop {
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap_or(0) == 0 {
                        return;
                    }
                }
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")?
                            .trim()
                            .parse()
                            .ok()
                    })
                    .unwrap_or(0);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let path = head.split(' ').nth(1).unwrap().to_owned();
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                match self.reply(Call { path, head, body }) {
                    Reply::Drop => return,
                    Reply::Http(status, body, extra) => {
                        let text = format!(
                            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}\r\n{body}",
                            body.len()
                        );
                        if stream.write_all(text.as_bytes()).is_err() {
                            return;
                        }
                    }
                }
            }
        }

        fn reply(&self, call: Call) -> Reply {
            let mut state = self.state.lock().unwrap();
            let method = call.method().to_owned();
            let body = call.body.clone();
            state.calls.push(call);
            let scripted = state
                .script
                .get_mut(method.as_str())
                .and_then(VecDeque::pop_front)
                .flatten();
            let result = match method.as_str() {
                "sendMessage" => {
                    state.sent += 1;
                    json!({"message_id": 100 + state.sent})
                }
                "getUpdates" => {
                    let offset = body["offset"].as_i64().unwrap_or(0);
                    state
                        .updates
                        .retain(|update| update["update_id"].as_i64() >= Some(offset));
                    json!(state.updates)
                }
                _ => json!(true),
            };
            drop(state);
            if let Some(reply) = scripted {
                return reply;
            }
            if result == json!([]) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Reply::Http(
                200,
                json!({"ok": true, "result": result}).to_string(),
                String::new(),
            )
        }
    }

    /// A refused request as Telegram answers it, with the token in its description.
    pub(crate) fn refused(status: u16, retry_after: u32) -> Option<Reply> {
        let body = json!({
            "ok": false, "error_code": status, "description": format!("bad {TOKEN}"),
            "parameters": {"retry_after": retry_after},
        });
        Some(Reply::Http(status, body.to_string(), String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Api, Reply, TOKEN, refused};
    use super::*;
    use crate::runner::test_support::{Captured, capture_logs};

    fn client(api: &Api) -> TelegramBotClient {
        TelegramBotClient::with_base_url(TOKEN, &api.base_url, Arc::default()).unwrap()
    }

    /// Fail when a log event or an error holds the token or the base URL.
    fn no_secret(events: &Mutex<Vec<Captured>>, error: Option<&TelegramBotError>, base_url: &str) {
        let dump = format!("{:?} {error:?}", events.lock().unwrap());
        for secret in [TOKEN, base_url, "api.telegram.org/bot"] {
            assert!(!dump.contains(secret), "{dump}");
        }
    }

    #[test]
    fn send_message_posts_json_with_an_inline_keyboard() {
        let api = Api::start();
        let markup =
            json!({"inline_keyboard": [[{"text": "A", "callback_data": "s:abcd1234:0:0"}]]});
        let client = client(&api);
        let result = client
            .send_message(987, "Pick one", Some(markup.clone()), None)
            .unwrap();
        assert_eq!(result["result"]["message_id"], 101);
        client.send_message(1, "<b>x</b>", None, None).unwrap();
        let calls = api.state.lock().unwrap().calls.clone();
        assert_eq!(calls[0].path, format!("/bot{TOKEN}/sendMessage"));
        assert!(
            calls[0]
                .head
                .to_ascii_lowercase()
                .contains("content-type: application/json\r\n")
        );
        assert_eq!(
            calls[0].body,
            json!({"chat_id": 987, "text": "Pick one", "reply_markup": markup})
        );
        assert_eq!(calls[1].body, json!({"chat_id": 1, "text": "<b>x</b>"}));
    }

    #[test]
    fn the_other_methods_post_the_expected_bodies() {
        let api = Api::start();
        let client = client(&api);
        client
            .edit_message_text(5, 6, "Closed", None, None)
            .unwrap();
        client.edit_message_reply_markup(5, 6, None).unwrap();
        client.answer_callback_query("cb1", "Closed").unwrap();
        api.push(json!({"message": {"text": "hi"}}));
        let updates = client.get_updates(Some(1), 3).unwrap();
        assert_eq!(
            updates,
            [json!({"message": {"text": "hi"}, "update_id": 1})]
        );
        let empty = json!({"inline_keyboard": []});
        for (method, body) in [
            (
                "editMessageText",
                json!({"chat_id": 5, "message_id": 6, "text": "Closed", "reply_markup": empty}),
            ),
            (
                "editMessageReplyMarkup",
                json!({"chat_id": 5, "message_id": 6, "reply_markup": empty}),
            ),
            (
                "answerCallbackQuery",
                json!({"callback_query_id": "cb1", "text": "Closed"}),
            ),
            (
                "getUpdates",
                json!({"offset": 1, "timeout": 3, "allowed_updates": ["message", "callback_query"]}),
            ),
        ] {
            assert_eq!(api.of(method), [body], "{method}");
        }
    }

    #[test]
    fn http_429_waits_and_retries_three_times() {
        let api = Api::start();
        let mut client = client(&api);
        let waits = Arc::new(Mutex::new(Vec::new()));
        let seen = waits.clone();
        client.wait = Arc::new(move |seconds| {
            seen.lock().unwrap().push(seconds);
            false
        });
        let (_guard, events) = capture_logs();
        api.script("sendMessage", vec![refused(429, 7)]);
        assert_eq!(client.send_message(1, "x", None, None).unwrap()["ok"], true);
        assert_eq!(*waits.lock().unwrap(), [7.0]);
        assert_eq!(api.of("sendMessage").len(), 2);
        api.script("sendMessage", vec![refused(429, 2); 4]);
        let error = client.send_message(1, "x", None, None).unwrap_err();
        assert_eq!(
            (error.status_code, error.kind),
            (Some(429), ErrorKind::Other)
        );
        assert_eq!(error.description, "bad [REDACTED]");
        assert_eq!(api.of("sendMessage").len(), 5);
        client.wait = Arc::new(|_| true);
        assert!(client.send_message(1, "x", None, None).is_err());
        assert_eq!(api.of("sendMessage").len(), 6);
        no_secret(&events, Some(&error), &api.base_url);
    }

    #[test]
    fn a_fatal_status_gives_its_own_kind_without_a_retry() {
        let (_guard, events) = capture_logs();
        for (status, kind) in [
            (401, ErrorKind::Unauthorized),
            (403, ErrorKind::Forbidden),
            (409, ErrorKind::Conflict),
        ] {
            let api = Api::start();
            api.script("getUpdates", vec![refused(status, 0)]);
            let error = client(&api).get_updates(None, 0).unwrap_err();
            assert!(error.is_fatal());
            assert_eq!(
                (error.kind, error.status_code),
                (kind, Some(i64::from(status)))
            );
            assert_eq!(api.of("getUpdates").len(), 1);
            no_secret(&events, Some(&error), &api.base_url);
        }
        let api = Api::start();
        let body = json!({"ok": false, "error_code": 409, "description": "Conflict"}).to_string();
        api.script(
            "getUpdates",
            vec![Some(Reply::Http(200, body, String::new()))],
        );
        assert_eq!(
            client(&api).get_updates(None, 0).unwrap_err().kind,
            ErrorKind::Conflict
        );
    }

    #[test]
    fn a_dropped_connection_is_not_retried() {
        let (_guard, events) = capture_logs();
        let api = Api::start();
        for method in ["sendMessage", "editMessageText"] {
            api.script(method, vec![Some(Reply::Drop)]);
            let client = client(&api);
            let error = match method {
                "sendMessage" => client.send_message(1, "x", None, None),
                _ => client.edit_message_text(1, 2, "x", None, None),
            }
            .unwrap_err();
            assert_eq!((error.status_code, error.is_fatal()), (None, false));
            assert_eq!(api.of(method).len(), 1);
            no_secret(&events, Some(&error), &api.base_url);
        }
    }

    #[test]
    fn a_connection_failure_is_retried_once_except_for_a_message() {
        let (_guard, events) = capture_logs();
        // Nothing listens on this port, so the real transport reports a connection failure.
        let closed =
            TelegramBotClient::with_base_url(TOKEN, "http://127.0.0.1:1", Arc::default()).unwrap();
        let edit = closed.edit_message_text(1, 2, "x", None, None).unwrap_err();
        assert_eq!(events.lock().unwrap().len(), 2);
        closed.send_message(1, "x", None, None).unwrap_err();
        assert_eq!(events.lock().unwrap().len(), 3);
        no_secret(&events, Some(&edit), "http://127.0.0.1:1");
        let api = Api::start();
        let mut flaky = client(&api);
        let (real, tries) = (flaky.send.clone(), Mutex::new(0));
        flaky.send = Arc::new(move |url, body, timeout| {
            *tries.lock().unwrap() += 1;
            if *tries.lock().unwrap() == 1 {
                return Err(SendError::Connect);
            }
            real(url, body, timeout)
        });
        assert_eq!(flaky.answer_callback_query("cb", "").unwrap()["ok"], true);
        assert_eq!(
            api.of("answerCallbackQuery"),
            [json!({"callback_query_id": "cb"})]
        );
    }

    #[test]
    fn a_redirect_is_refused() {
        let (_guard, events) = capture_logs();
        let (api, target) = (Api::start(), Api::start());
        let location = format!("Location: {}/steal\r\n", target.base_url);
        api.script(
            "sendMessage",
            vec![Some(Reply::Http(302, String::new(), location))],
        );
        let error = client(&api).send_message(1, "x", None, None).unwrap_err();
        assert_eq!(error.status_code, Some(302));
        assert!(target.state.lock().unwrap().calls.is_empty());
        no_secret(&events, Some(&error), &api.base_url);
    }

    #[test]
    fn a_response_is_capped_at_64_kib() {
        let api = Api::start();
        let body = json!({"ok": true, "result": {"pad": "x".repeat(70 * 1024)}}).to_string();
        api.script(
            "sendMessage",
            vec![Some(Reply::Http(200, body, String::new()))],
        );
        let error = client(&api).send_message(1, "x", None, None).unwrap_err();
        assert!(error.to_string().contains("invalid JSON"));
    }

    #[test]
    fn the_client_hides_the_token_and_rejects_bad_input() {
        let new =
            |token: &str, url: &str| TelegramBotClient::with_base_url(token, url, Arc::default());
        assert_eq!(
            format!("{:?}", new(TOKEN, DEFAULT_API_BASE_URL).unwrap()),
            "TelegramBotClient(<redacted>)"
        );
        for url in [
            "",
            "ftp://example.com",
            "http://",
            "http://h/?q=1",
            "http://h #x",
            "http://h:99999",
        ] {
            assert!(new(TOKEN, url).unwrap_err().contains("base URL"), "{url}");
        }
        assert!(
            new("  ", DEFAULT_API_BASE_URL)
                .unwrap_err()
                .contains("token")
        );
    }

    #[test]
    fn a_stop_request_wakes_a_wait() {
        let stop = Arc::new(Stop::default());
        assert!(!stop.wait(0.01));
        let other = stop.clone();
        let waiter = std::thread::spawn(move || other.wait(f64::MAX));
        stop.set();
        assert!(waiter.join().unwrap());
        assert!(stop.is_set());
    }
}
