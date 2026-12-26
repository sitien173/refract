//! The session ask routes. The hook routes sit behind `ask_token`.
//! The dashboard routes sit behind CSRF.
//!
//! No route logs question text, message text, answers, or a token.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::response::Response;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::api::http::ask::truthy;
use crate::api::http::common::{
    DashboardState, Handler, MALFORMED_BODY, MAX_CSRF_DRAIN_BYTES, NOTHING_MODIFIED, Req,
    api_error_recovery, api_error_unchanged, api_json_response, api_runtime, check_csrf,
    check_same_origin_get, constant_time_eq, dashboard_route, handler, loopback_route,
};
use crate::scheduling::session_asks::{
    AnswerSource, SessionAsk, SessionAskError, SessionAskKind, SessionAskRegistry, SessionAskState,
};
use crate::store::py_strip;

const MAX_BODY_BYTES: usize = 256 * 1024;
const WAIT_S: f64 = 25.0;
const NO_CHANGE: &str = "No session ask was changed.";
const MAX_CHANNEL_ASKS: usize = 4096;
const CHANNEL_ASK_LIFETIME: Duration = Duration::from_secs(3600);

/// What the routes of one router share: the asks that the channel route reports on, in the order that they were added,
/// and how long a wait lasts.
struct Context {
    channels: Mutex<IndexMap<String, Instant>>,
    wait_s: f64,
}

type Channels = Arc<Context>;

fn unauthorized() -> Response {
    api_error_recovery(
        "Unauthorized",
        401,
        "unauthorized",
        NO_CHANGE,
        "Read ask_token from daemon.json in the Refract home directory.",
    )
}

/// True when the request carries the daemon token that the plugin hooks read.
pub(crate) fn authorized(state: &DashboardState, request: &Req) -> bool {
    let header = request.header("authorization").unwrap_or_default();
    let (scheme, supplied) = header.split_once(' ').unwrap_or((header.as_str(), ""));
    let expected = state.ask_token();
    !expected.is_empty()
        && scheme.eq_ignore_ascii_case("bearer")
        && constant_time_eq(supplied.as_bytes(), expected.as_bytes())
}

fn invalid(message: &str) -> Response {
    api_error_unchanged(message, 400, "invalid_request", NO_CHANGE)
}

/// Read a JSON object body of at most `MAX_BODY_BYTES`.
async fn read_object(request: &mut Req) -> Result<Map<String, Value>, Response> {
    read_limited_object(request, NO_CHANGE).await
}

/// `read_object` for another route, whose errors say `unchanged`.
pub(crate) async fn read_limited_object(
    request: &mut Req,
    unchanged: &str,
) -> Result<Map<String, Value>, Response> {
    let invalid = |message| api_error_unchanged(message, 400, "invalid_request", unchanged);
    let Ok(raw) = request.body_bytes().await else {
        return Err(invalid(MALFORMED_BODY));
    };
    if raw.len() > MAX_BODY_BYTES {
        return Err(invalid("Request body is too large"));
    }
    match serde_json::from_slice::<Value>(&raw) {
        Err(_) => Err(invalid("Malformed JSON body")),
        Ok(Value::Object(body)) => Ok(body),
        Ok(_) => Err(invalid("JSON body must be an object")),
    }
}

/// A non-blank string field.
fn text<'a>(body: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|value| !py_strip(value).is_empty())
}

/// The optional `prompt_id`: absent is None, and a value that is not a non-blank string is a 400 response.
fn prompt_id(body: &Map<String, Value>) -> Result<Option<String>, Response> {
    match body.get("prompt_id") {
        None => Ok(None),
        Some(Value::String(value)) if !py_strip(value).is_empty() => Ok(Some(value.clone())),
        Some(_) => Err(invalid("prompt_id must be a non-empty string")),
    }
}

fn valid_questions(value: Option<&Value>) -> bool {
    let Some(items) = value
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    else {
        return false;
    };
    let mut seen = HashSet::new();
    for item in items {
        let Some(map) = item.as_object() else {
            return false;
        };
        let Some(question) = map
            .get("question")
            .and_then(Value::as_str)
            .filter(|question| !py_strip(question).is_empty())
        else {
            return false;
        };
        if !seen.insert(question.to_owned()) {
            return false;
        }
        let options_valid = map
            .get("options")
            .and_then(Value::as_array)
            .is_some_and(|options| {
                options.iter().all(|option| {
                    option
                        .as_object()
                        .is_some_and(|option| option.get("label").is_some_and(Value::is_string))
                })
            });
        if !options_valid {
            return false;
        }
    }
    true
}

fn unknown() -> Response {
    api_error_unchanged("Session ask not found", 404, "unknown_ask", NO_CHANGE)
}

fn item(registry: &SessionAskRegistry, ask: &SessionAsk) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(ask.id));
    map.insert("kind".into(), json!(ask.kind.as_str()));
    map.insert("session_id".into(), json!(ask.session_id));
    map.insert("cwd".into(), json!(ask.cwd));
    map.insert("questions".into(), Value::Array(ask.questions.clone()));
    map.insert("message".into(), json!(ask.message));
    if ask.kind == SessionAskKind::Permission {
        map.insert("request_id".into(), json!(ask.request_id));
        map.insert("tool_name".into(), json!(ask.tool_name));
        map.insert("description".into(), json!(ask.description));
        map.insert("input_preview".into(), json!(ask.input_preview));
    }
    map.insert("created_at".into(), json!(registry.utc_iso(ask.created_at)));
    map.insert("deadline_at".into(), json!(registry.utc_iso(ask.deadline)));
    Value::Object(map)
}

/// The answer string of one question: the labels joined with ", ", then the other text.
fn answer_value(question: &Value, entry: &Value) -> Result<String, Response> {
    let Some(entry) = entry.as_object() else {
        return Err(invalid(
            "Each answer must be an object with labels and other",
        ));
    };
    let labels: Vec<String> = match entry.get("labels") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let labels: Option<Vec<String>> = items
                .iter()
                .map(|label| label.as_str().map(str::to_owned))
                .collect();
            match labels {
                Some(labels) => labels,
                None => return Err(invalid("labels must be a list of strings")),
            }
        }
        Some(_) => return Err(invalid("labels must be a list of strings")),
    };
    let other = match entry.get("other") {
        None => "",
        Some(Value::String(other)) => other.as_str(),
        Some(_) => return Err(invalid("other must be a string")),
    };
    let known: HashSet<&str> = question["options"]
        .as_array()
        .map(|options| {
            options
                .iter()
                .filter_map(|option| option["label"].as_str())
                .collect()
        })
        .unwrap_or_default();
    if labels.iter().any(|label| !known.contains(label.as_str())) {
        return Err(invalid("Unknown label"));
    }
    if labels.len() > 1 && !question.get("multiSelect").is_some_and(truthy) {
        return Err(invalid("This question takes one label"));
    }
    let other = py_strip(other);
    if labels.is_empty() && other.is_empty() {
        return Err(invalid("Give at least one label or other text"));
    }
    let mut parts = labels;
    if !other.is_empty() {
        parts.push(other.to_owned());
    }
    Ok(parts.join(", "))
}

fn prune_channel_asks(channels: &mut IndexMap<String, Instant>, registry: &SessionAskRegistry) {
    let now = Instant::now();
    channels.retain(|ask_id, created| {
        now.duration_since(*created) <= CHANNEL_ASK_LIFETIME && registry.get(ask_id).is_some()
    });
}

fn track_channel_ask(context: &Channels, registry: &SessionAskRegistry, ask_id: &str) {
    let mut channels = context
        .channels
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_channel_asks(&mut channels, registry);
    if channels.len() >= MAX_CHANNEL_ASKS {
        channels.shift_remove_index(0);
    }
    channels.insert(ask_id.to_owned(), Instant::now());
}

async fn create(state: DashboardState, mut request: Req, channels: Channels) -> Response {
    if !authorized(&state, &request) {
        return unauthorized();
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let registry = &runtime.session_asks;
    let body = match read_object(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let cwd = body.get("cwd").and_then(Value::as_str);
    let (Some(session_id), Some(cwd)) = (text(&body, "session_id"), cwd) else {
        return invalid("session_id must be a non-empty string and cwd a string");
    };
    let channel = body.get("channel") == Some(&Value::Bool(true));
    let ask = match body.get("kind").and_then(Value::as_str) {
        Some("question") => {
            if !valid_questions(body.get("questions")) {
                return invalid("questions must be a non-empty list of questions with options");
            }
            let questions = body["questions"].as_array().cloned().unwrap_or_default();
            registry.create_question(session_id, cwd, questions)
        }
        Some("reply") => {
            let Some(message) = text(&body, "message") else {
                return invalid("message must be a non-empty string");
            };
            let prompt = match prompt_id(&body) {
                Ok(prompt) => prompt,
                Err(response) => return response,
            };
            let ask = registry.create_reply(session_id, cwd, message, prompt.as_deref());
            if channel {
                track_channel_ask(&channels, registry, &ask.id);
            }
            ask
        }
        Some("permission") => {
            let request_id = text(&body, "request_id");
            let tool_name = text(&body, "tool_name");
            let description = body.get("description").and_then(Value::as_str);
            let input_preview = body.get("input_preview").and_then(Value::as_str);
            let (Some(request_id), Some(tool_name), Some(description), Some(input_preview)) =
                (request_id, tool_name, description, input_preview)
            else {
                return invalid("Invalid permission request");
            };
            let ask = registry.create_permission(
                session_id,
                cwd,
                request_id,
                tool_name,
                description,
                input_preview,
            );
            if channel {
                track_channel_ask(&channels, registry, &ask.id);
            }
            ask
        }
        _ => return invalid("kind must be question, reply or permission"),
    };
    api_json_response(&json!({
        "id": ask.id,
        "deadline_s": (ask.deadline - ask.created_at).round_ties_even() as i64,
    }))
}

async fn channel(state: DashboardState, mut request: Req, channels: Channels) -> Response {
    if !authorized(&state, &request) {
        return unauthorized();
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let registry = &runtime.session_asks;
    let body = match read_object(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Some(session_id) = text(&body, "session_id") else {
        return invalid("session_id must be a non-empty string");
    };
    let deadline = Instant::now() + Duration::from_secs_f64(channels.wait_s);
    loop {
        let ids: Vec<String> = {
            let mut guard = channels
                .channels
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            prune_channel_asks(&mut guard, registry);
            guard.keys().cloned().collect()
        };
        let mut items = Vec::new();
        for ask_id in ids {
            let Some(mut ask) = registry.get(&ask_id) else {
                continue;
            };
            if ask.session_id != session_id {
                continue;
            }
            if ask.state == SessionAskState::Open {
                match registry.wait(&ask_id, 0.0).await {
                    Ok(waited) => ask = waited,
                    Err(_) => continue,
                }
            }
            if ask.state == SessionAskState::Answered && ask.source.is_some() {
                let source = ask.source.map_or("", AnswerSource::as_str);
                if ask.kind == SessionAskKind::Permission {
                    items.push(json!({
                        "ask_id": ask.id, "request_id": ask.request_id, "behavior": ask.verdict,
                    }));
                } else {
                    items.push(json!({"ask_id": ask.id, "reply": ask.reply, "source": source}));
                }
            }
            if ask.state != SessionAskState::Open {
                channels
                    .channels
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .shift_remove(&ask_id);
            }
        }
        let now = Instant::now();
        if !items.is_empty() || now >= deadline {
            return api_json_response(&json!({"items": items}));
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(remaining.min(Duration::from_secs(1))).await;
    }
}

async fn wait(state: DashboardState, request: Req, context: Channels) -> Response {
    if !authorized(&state, &request) {
        return unauthorized();
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    match runtime
        .session_asks
        .wait(request.param("ask_id"), context.wait_s)
        .await
    {
        Ok(ask) => api_json_response(&json!({
            "state": ask.state.as_str(), "answers": ask.answers, "reply": ask.reply,
            "source": ask.source.map(AnswerSource::as_str),
        })),
        Err(_) => unknown(),
    }
}

async fn close(state: DashboardState, mut request: Req) -> Response {
    if !authorized(&state, &request) {
        return unauthorized();
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let body = match read_object(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Some(session_id) = text(&body, "session_id") else {
        return invalid("session_id must be a non-empty string");
    };
    let prompt = match prompt_id(&body) {
        Ok(prompt) => prompt,
        Err(response) => return response,
    };
    let closed = runtime
        .session_asks
        .close_session(session_id, prompt.as_deref());
    api_json_response(&json!({"closed": closed.len()}))
}

async fn listing(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let registry = &runtime.session_asks;
    let items: Vec<Value> = registry
        .open_asks()
        .iter()
        .map(|ask| item(registry, ask))
        .collect();
    api_json_response(&json!({"items": items}))
}

/// The answers of a tool question, checked against its options.
fn question_answers(
    ask: &SessionAsk,
    body: &Map<String, Value>,
) -> Result<IndexMap<String, String>, Response> {
    let Some(given) = body.get("answers").and_then(Value::as_object) else {
        return Err(invalid("answers must be an object"));
    };
    let by_text: IndexMap<&str, &Value> = ask
        .questions
        .iter()
        .filter_map(|question| Some((question["question"].as_str()?, question)))
        .collect();
    let mut values = IndexMap::new();
    for (question_text, entry) in given {
        let Some(question) = by_text.get(question_text.as_str()) else {
            return Err(invalid("Unknown question"));
        };
        values.insert(question_text.clone(), answer_value(question, entry)?);
    }
    Ok(values)
}

async fn answer(state: DashboardState, mut request: Req) -> Response {
    if let Some(rejection) = check_csrf(&state, &request) {
        request.drain_body(MAX_CSRF_DRAIN_BYTES).await;
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let registry = &runtime.session_asks;
    let body = match read_object(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Some(ask) = registry.get(request.param("ask_id")) else {
        return unknown();
    };
    let outcome = if ask.state != SessionAskState::Open {
        Err(SessionAskError::Closed(ask.id.clone()))
    } else {
        match ask.kind {
            SessionAskKind::Reply => {
                let Some(reply) = body
                    .get("reply")
                    .and_then(Value::as_str)
                    .filter(|reply| !py_strip(reply).is_empty())
                else {
                    return invalid("reply must be a non-empty string");
                };
                registry.send_reply(&ask.id, reply, AnswerSource::Dashboard)
            }
            SessionAskKind::Permission => {
                let Some(verdict) = body.get("verdict").and_then(Value::as_str) else {
                    return invalid("verdict must be allow or deny");
                };
                registry.resolve_permission(&ask.id, verdict, AnswerSource::Dashboard)
            }
            SessionAskKind::Question => {
                let values = match question_answers(&ask, &body) {
                    Ok(values) => values,
                    Err(response) => return response,
                };
                registry.answer(&ask.id, &values, AnswerSource::Dashboard)
            }
        }
    };
    match outcome {
        Ok(done) => api_json_response(&json!({"state": done.state.as_str()})),
        Err(SessionAskError::NotFound(_)) => unknown(),
        Err(SessionAskError::Closed(_)) => {
            api_error_unchanged("Session ask is closed", 409, "ask_closed", NOTHING_MODIFIED)
        }
        Err(SessionAskError::Invalid(message)) => invalid(&message),
    }
}

/// A handler that shares the channel asks of one router.
fn bound<F, Fut>(channels: &Channels, function: F) -> Handler
where
    F: Fn(DashboardState, Req, Channels) -> Fut + Copy + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let channels = channels.clone();
    handler(move |state, request| function(state, request, channels.clone()))
}

pub fn session_ask_routes(state: &DashboardState) -> Router {
    session_ask_routes_with(state, WAIT_S)
}

/// The routes with `wait_s` as the time of a wait and of a channel poll.
pub fn session_ask_routes_with(state: &DashboardState, wait_s: f64) -> Router {
    let channels: Channels = Arc::new(Context {
        channels: Mutex::new(IndexMap::new()),
        wait_s,
    });
    let loopback = |function| loopback_route(state, vec![("POST", function)]);
    Router::new()
        .route("/session-ask", loopback(bound(&channels, create)))
        .route("/session-ask/close", loopback(handler(close)))
        .route("/session-ask/channel", loopback(bound(&channels, channel)))
        .route(
            "/session-ask/{ask_id}/wait",
            loopback(bound(&channels, wait)),
        )
        .route(
            "/dashboard/api/session-questions",
            dashboard_route(state, true, vec![("GET", handler(listing))]),
        )
        .route(
            "/dashboard/api/session-questions/{ask_id}/answer",
            dashboard_route(state, true, vec![("POST", handler(answer))]),
        )
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;
    use crate::api::http::common::DashboardOptions;
    use crate::api::http::common::test_util::serve_as;
    use crate::api::http::test_fixture::{ASK_TOKEN, Fixture, assert_error, json_of};
    use crate::api::mcp::app::test_http::{Reply, request};
    use crate::runtime::RuntimeOptions;
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    fn questions() -> Value {
        json!([
            {
                "question": "Which color?", "header": "Color",
                "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}],
                "multiSelect": false,
            },
            {
                "question": "Which sizes?", "header": "Size",
                "options": [{"label": "S", "description": "s"}, {"label": "M", "description": "m"}],
                "multiSelect": true,
            },
        ])
    }

    async fn create_question(fixture: &Fixture) -> String {
        let reply = fixture
            .hook_post(
                "/session-ask",
                &json!({"kind": "question", "session_id": "s1", "cwd": "/work/proj", "questions": questions()}),
            )
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        json_of(&reply)["id"].as_str().unwrap().to_owned()
    }

    async fn create_reply(fixture: &Fixture, session: &str, extra: Value) -> Reply {
        let mut body =
            json!({"kind": "reply", "session_id": session, "cwd": "/w", "message": "Go on?"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        fixture.hook_post("/session-ask", &body).await
    }

    fn answer_path(ask_id: &str) -> String {
        format!("/dashboard/api/session-questions/{ask_id}/answer")
    }

    fn valid_answers() -> Value {
        json!({"answers": {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}})
    }

    fn open_count(fixture: &Fixture) -> usize {
        fixture.harness.runtime.session_asks.open_asks().len()
    }

    #[tokio::test]
    async fn a_question_returns_an_id_and_a_deadline_and_the_dashboard_lists_it() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;

        let listing = fixture.get("/dashboard/api/session-questions").await;

        assert_eq!(listing.status, 200);
        assert_eq!(listing.header("cache-control"), Some("no-store"));
        let body = json_of(&listing);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        let mut keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "created_at",
                "cwd",
                "deadline_at",
                "id",
                "kind",
                "message",
                "questions",
                "session_id"
            ]
        );
        assert_eq!(item["id"], ask_id.as_str());
        assert_eq!(
            (
                item["kind"].as_str(),
                item["session_id"].as_str(),
                item["cwd"].as_str()
            ),
            (Some("question"), Some("s1"), Some("/work/proj"))
        );
        assert_eq!(item["questions"], questions());
        assert_eq!(item["message"], "");
        let (created, deadline) = (
            item["created_at"].as_str().unwrap(),
            item["deadline_at"].as_str().unwrap(),
        );
        assert!(
            created.ends_with("+00:00") && deadline.ends_with("+00:00"),
            "{created} {deadline}"
        );
        assert!(created < deadline);
    }

    #[tokio::test]
    async fn a_reply_reports_the_reply_deadline_and_lists_without_questions() {
        let fixture = Fixture::start().await;
        let reply = create_reply(&fixture, "s1", json!({})).await;
        assert_eq!(reply.status, 200);
        assert_eq!(json_of(&reply)["deadline_s"], 3540);

        let listing = json_of(&fixture.get("/dashboard/api/session-questions").await);
        assert_eq!(listing["items"][0]["kind"], "reply");
        assert_eq!(listing["items"][0]["message"], "Go on?");
        assert_eq!(listing["items"][0]["questions"], json!([]));
    }

    #[tokio::test]
    async fn a_reply_rounds_the_deadline_on_an_inexact_clock() {
        // (12844.0061 + 3540.0) - 12844.0061 is 3539.999999999998 in binary floating point.
        let fixture = Fixture::start_custom(RuntimeOptions {
            session_ask_clock: Some(Arc::new(|| 12844.0061)),
            ..RuntimeOptions::default()
        })
        .await;
        let reply = create_reply(&fixture, "s1", json!({})).await;
        assert_eq!(reply.status, 200);
        assert_eq!(json_of(&reply)["deadline_s"], 3540);
    }

    #[tokio::test]
    async fn a_permission_ask_lists_its_request_and_the_dashboard_allows_it_through_the_channel() {
        let fixture = Fixture::start().await;
        let created = fixture
            .hook_post(
                "/session-ask",
                &json!({
                    "kind": "permission", "session_id": "s1", "cwd": "/w", "request_id": "r1",
                    "tool_name": "Bash", "description": "run ls", "input_preview": "ls -la", "channel": true,
                }),
            )
            .await;
        assert_eq!(created.status, 200, "{}", created.body);
        let ask_id = json_of(&created)["id"].as_str().unwrap().to_owned();

        let listing = json_of(&fixture.get("/dashboard/api/session-questions").await);
        let item = &listing["items"][0];
        assert_eq!(item["kind"], "permission");
        assert_eq!(
            (
                &item["request_id"],
                &item["tool_name"],
                &item["description"],
                &item["input_preview"]
            ),
            (
                &json!("r1"),
                &json!("Bash"),
                &json!("run ls"),
                &json!("ls -la")
            )
        );

        let answered = fixture
            .browser_post(&answer_path(&ask_id), &json!({"verdict": "allow"}))
            .await;
        assert_eq!(
            (answered.status, json_of(&answered)),
            (200, json!({"state": "answered"}))
        );

        let polled = fixture
            .hook_post("/session-ask/channel", &json!({"session_id": "s1"}))
            .await;
        assert_eq!(
            (polled.status, json_of(&polled)),
            (
                200,
                json!({"items": [{"ask_id": ask_id, "request_id": "r1", "behavior": "allow"}]})
            )
        );
    }

    /// A daemon whose channel polls do not wait, over a session-ask clock that the test moves.
    async fn polling_daemon() -> (Harness, SocketAddr, Arc<Mutex<f64>>) {
        let now = Arc::new(Mutex::new(0.0));
        let clock = now.clone();
        let harness = Harness::build(
            ClosureDrivers::succeeding(),
            |_| {},
            RuntimeOptions {
                session_ask_clock: Some(Arc::new(move || *clock.lock().unwrap())),
                ..RuntimeOptions::default()
            },
            false,
        )
        .await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ask_token: ASK_TOKEN.to_owned(),
            ..DashboardOptions::default()
        });
        let address = serve_as(session_ask_routes_with(&state, 0.0), None).await;
        (harness, address, now)
    }

    async fn hook(address: SocketAddr, path: &str, body: &Value) -> Reply {
        let bearer = format!("Bearer {ASK_TOKEN}");
        let headers = [
            ("Content-Type", "application/json"),
            ("Authorization", bearer.as_str()),
        ];
        request(address, "POST", path, &headers, body.to_string().as_bytes()).await
    }

    async fn verdict(address: SocketAddr, ask_id: &str, verdict: &str) -> Reply {
        let origin = format!("http://{address}");
        let headers = [
            ("Origin", origin.as_str()),
            ("X-Refract-Dashboard", "1"),
            ("Content-Type", "application/json"),
        ];
        let body = json!({"verdict": verdict}).to_string();
        request(
            address,
            "POST",
            &answer_path(ask_id),
            &headers,
            body.as_bytes(),
        )
        .await
    }

    async fn poll(address: SocketAddr, session: &str) -> Value {
        let reply = hook(
            address,
            "/session-ask/channel",
            &json!({"session_id": session}),
        )
        .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        json_of(&reply)["items"].clone()
    }

    async fn channel_reply(address: SocketAddr, session: &str, marked: bool) -> String {
        let body = json!({"kind": "reply", "session_id": session, "cwd": "", "message": "m", "channel": marked});
        let reply = hook(address, "/session-ask", &body).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        json_of(&reply)["id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn a_permission_verdict_is_taken_once_and_delivered_once_to_its_session() {
        let (_harness, address, _now) = polling_daemon().await;
        let body = json!({
            "kind": "permission", "session_id": "a", "cwd": "", "request_id": "request-1",
            "tool_name": "Bash", "description": "Run", "input_preview": "ls", "channel": true,
        });
        let created = hook(address, "/session-ask", &body).await;
        assert_eq!(created.status, 200, "{}", created.body);
        let ask_id = json_of(&created)["id"].as_str().unwrap().to_owned();

        assert_eq!(verdict(address, &ask_id, "maybe").await.status, 400);
        assert_eq!(verdict(address, &ask_id, "allow").await.status, 200);
        assert_eq!(verdict(address, &ask_id, "deny").await.status, 409);
        assert_eq!(verdict(address, "unknown", "allow").await.status, 404);

        assert_eq!(poll(address, "b").await, json!([]));
        assert_eq!(
            poll(address, "a").await,
            json!([{"ask_id": ask_id, "request_id": "request-1", "behavior": "allow"}])
        );
        assert_eq!(poll(address, "a").await, json!([]));
    }

    #[tokio::test]
    async fn an_answer_before_the_poll_reaches_only_its_session_and_only_once() {
        let (harness, address, _now) = polling_daemon().await;
        let ask_id = channel_reply(address, "a", true).await;
        harness
            .runtime
            .session_asks
            .send_reply(&ask_id, "answer", AnswerSource::Dashboard)
            .unwrap();

        assert_eq!(poll(address, "b").await, json!([]));
        assert_eq!(
            poll(address, "a").await,
            json!([{"ask_id": ask_id, "reply": "answer", "source": "dashboard"}])
        );
        assert_eq!(poll(address, "a").await, json!([]));
    }

    #[tokio::test]
    async fn a_channel_poll_renews_only_the_marked_asks_of_its_own_session() {
        let (harness, address, now) = polling_daemon().await;
        let registry = harness.runtime.session_asks.clone();
        for (session, marked) in [("a", true), ("b", true), ("c", false)] {
            channel_reply(address, session, marked).await;
        }
        let open = || -> Vec<String> {
            registry.sweep();
            registry
                .open_asks()
                .into_iter()
                .map(|ask| ask.session_id)
                .collect()
        };
        *now.lock().unwrap() = 50.0;
        let unauthorized = request(
            address,
            "POST",
            "/session-ask/channel",
            &[("Content-Type", "application/json")],
            br#"{"session_id": "a"}"#,
        )
        .await;
        assert_eq!(unauthorized.status, 401);
        poll(address, "a").await;
        *now.lock().unwrap() = 61.0;
        assert_eq!(open(), ["a"]);
        for moment in [100.0, 150.0] {
            *now.lock().unwrap() = moment;
            poll(address, "a").await;
            assert_eq!(open(), ["a"]);
        }
        let ask_id = registry.open_asks()[0].id.clone();
        registry
            .send_reply(&ask_id, "telegram answer", AnswerSource::Telegram)
            .unwrap();
        assert_eq!(
            poll(address, "a").await,
            json!([{"ask_id": ask_id, "reply": "telegram answer", "source": "telegram"}])
        );
    }

    #[tokio::test]
    async fn a_permission_with_an_unknown_verdict_is_400_and_stays_open() {
        let fixture = Fixture::start().await;
        let created = fixture
            .hook_post(
                "/session-ask",
                &json!({
                    "kind": "permission", "session_id": "s1", "cwd": "/w", "request_id": "r1",
                    "tool_name": "Bash", "description": "", "input_preview": "",
                }),
            )
            .await;
        let ask_id = json_of(&created)["id"].as_str().unwrap().to_owned();
        for body in [
            json!({}),
            json!({"verdict": 3}),
            json!({"verdict": "maybe"}),
        ] {
            let reply = fixture.browser_post(&answer_path(&ask_id), &body).await;
            assert_eq!(reply.status, 400, "{}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request");
        }
        assert_eq!(open_count(&fixture), 1);
    }

    #[tokio::test]
    async fn a_reply_through_the_channel_reports_the_dashboard_reply() {
        let fixture = Fixture::start().await;
        let created = create_reply(&fixture, "s1", json!({"channel": true})).await;
        let ask_id = json_of(&created)["id"].as_str().unwrap().to_owned();
        let other = create_reply(&fixture, "s2", json!({"channel": true})).await;
        assert_eq!(other.status, 200);
        fixture
            .browser_post(&answer_path(&ask_id), &json!({"reply": "yes"}))
            .await;

        let polled = fixture
            .hook_post("/session-ask/channel", &json!({"session_id": "s1"}))
            .await;

        assert_eq!(
            (polled.status, json_of(&polled)),
            (
                200,
                json!({"items": [{"ask_id": ask_id, "reply": "yes", "source": "dashboard"}]})
            )
        );
    }

    #[tokio::test]
    async fn the_channel_rejects_a_body_without_a_session_id() {
        let fixture = Fixture::start().await;
        for body in [
            json!({}),
            json!({"session_id": ""}),
            json!({"session_id": 4}),
            json!([]),
        ] {
            let reply = fixture.hook_post("/session-ask/channel", &body).await;
            assert_eq!(reply.status, 400, "{}", reply.body);
        }
    }

    #[tokio::test]
    async fn the_hook_routes_reject_a_missing_or_wrong_token_with_401() {
        let fixture = Fixture::start().await;
        let basic = format!("Basic {ASK_TOKEN}");
        let cases: [(&str, Vec<(&str, &str)>); 4] = [
            ("missing", vec![]),
            ("wrong", vec![("Authorization", "Bearer wrong")]),
            ("wrong-scheme", vec![("Authorization", basic.as_str())]),
            ("empty", vec![("Authorization", "Bearer ")]),
        ];
        let body =
            json!({"kind": "reply", "session_id": "s", "cwd": "/", "message": "m"}).to_string();
        for path in [
            "/session-ask",
            "/session-ask/x/wait",
            "/session-ask/close",
            "/session-ask/channel",
        ] {
            for (name, extra) in &cases {
                let mut headers = vec![("Content-Type", "application/json")];
                headers.extend(extra.iter().copied());
                let reply = fixture.raw("POST", path, &headers, body.as_bytes()).await;
                assert_eq!(reply.status, 401, "{path} {name}: {}", reply.body);
                assert_eq!(json_of(&reply)["code"], "unauthorized");
            }
        }
        assert_eq!(open_count(&fixture), 0);
    }

    #[tokio::test]
    async fn the_hook_routes_reject_every_token_when_the_daemon_has_none() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ..DashboardOptions::default()
        });
        let address = serve_as(session_ask_routes(&state), None).await;
        let headers = [
            ("Content-Type", "application/json"),
            ("Authorization", "Bearer "),
        ];

        let reply = request(
            address,
            "POST",
            "/session-ask/close",
            &headers,
            br#"{"session_id": "s"}"#,
        )
        .await;

        assert_eq!(reply.status, 401);
    }

    #[tokio::test]
    async fn create_rejects_an_invalid_body_with_400() {
        let fixture = Fixture::start().await;
        let q = questions();
        let bodies = [
            json!([]),
            json!({}),
            json!({"kind": "other", "session_id": "s", "cwd": "/"}),
            json!({"kind": "question", "session_id": "", "cwd": "/", "questions": q}),
            json!({"kind": "question", "session_id": "s", "cwd": 3, "questions": q}),
            json!({"kind": "question", "session_id": "s", "cwd": "/", "questions": []}),
            json!({"kind": "question", "session_id": "s", "cwd": "/", "questions": "x"}),
            json!({"kind": "question", "session_id": "s", "cwd": "/", "questions": [{"question": "", "options": []}]}),
            json!({"kind": "question", "session_id": "s", "cwd": "/", "questions": [{"question": "Q", "options": "x"}]}),
            json!({"kind": "question", "session_id": "s", "cwd": "/", "questions": [q[0], q[0]]}),
            json!({"kind": "reply", "session_id": "s", "cwd": "/", "message": ""}),
            json!({"kind": "reply", "session_id": "s", "cwd": "/"}),
            json!({"kind": "permission", "session_id": "s", "cwd": "/", "request_id": "r"}),
        ];
        for body in bodies {
            let reply = fixture.hook_post("/session-ask", &body).await;
            assert_eq!(reply.status, 400, "{body}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request");
        }
        assert_eq!(open_count(&fixture), 0);
    }

    #[tokio::test]
    async fn create_rejects_malformed_json_and_an_oversized_body_with_400() {
        let fixture = Fixture::start().await;
        let bearer = format!("Bearer {ASK_TOKEN}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ];

        let malformed = fixture
            .raw("POST", "/session-ask", &headers, b"{not json")
            .await;
        assert_eq!(malformed.status, 400);

        let huge = json!({"kind": "reply", "session_id": "s", "cwd": "/", "message": "x".repeat(MAX_BODY_BYTES + 1)});
        let oversized = fixture
            .raw(
                "POST",
                "/session-ask",
                &headers,
                huge.to_string().as_bytes(),
            )
            .await;
        assert_error(
            &oversized,
            400,
            "invalid_request",
            "Request body is too large",
        );
        assert_eq!(open_count(&fixture), 0);
    }

    #[tokio::test]
    async fn prompt_id_must_be_a_non_empty_string_when_present() {
        let fixture = Fixture::start().await;
        for prompt_id in [json!(""), json!(7), Value::Null, json!(["p"])] {
            let created = create_reply(&fixture, "s", json!({"prompt_id": prompt_id})).await;
            assert_eq!(created.status, 400, "{prompt_id}: {}", created.body);
            assert_eq!(json_of(&created)["code"], "invalid_request");
            let closed = fixture
                .hook_post(
                    "/session-ask/close",
                    &json!({"session_id": "s", "prompt_id": prompt_id}),
                )
                .await;
            assert_eq!(closed.status, 400, "{prompt_id}: {}", closed.body);
        }
        assert_eq!(open_count(&fixture), 0);
    }

    #[tokio::test]
    async fn a_reply_created_after_a_close_with_a_different_prompt_id_is_closed_at_once() {
        let fixture = Fixture::start().await;
        let closed = fixture
            .hook_post(
                "/session-ask/close",
                &json!({"session_id": "s1", "prompt_id": "p2"}),
            )
            .await;
        assert_eq!(json_of(&closed), json!({"closed": 0}));
        let created = create_reply(&fixture, "s1", json!({"prompt_id": "p1"})).await;
        assert_eq!(created.status, 200);
        let late_id = json_of(&created)["id"].as_str().unwrap().to_owned();

        let waited = fixture
            .hook_post(&format!("/session-ask/{late_id}/wait"), &json!({}))
            .await;
        assert_eq!(json_of(&waited)["state"], "closed");
        let listing = json_of(&fixture.get("/dashboard/api/session-questions").await);
        assert_eq!(listing["items"], json!([]));

        let same = create_reply(&fixture, "s1", json!({"prompt_id": "p2"})).await;
        let same_id = json_of(&same)["id"].as_str().unwrap().to_owned();
        let ask = fixture.harness.runtime.session_asks.get(&same_id).unwrap();
        assert_eq!(ask.state, SessionAskState::Open);
    }

    #[tokio::test]
    async fn wait_returns_the_answers_after_a_dashboard_answer() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        let wait_path = format!("/session-ask/{ask_id}/wait");
        let body = json!({"answers": {
            "Which color?": {"labels": ["Red"], "other": ""},
            "Which sizes?": {"labels": ["S", "M"], "other": "XXL"},
        }});

        let empty = json!({});
        let (waited, answered) = tokio::join!(fixture.hook_post(&wait_path, &empty), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture.browser_post(&answer_path(&ask_id), &body).await
        });

        assert_eq!(
            (answered.status, json_of(&answered)),
            (200, json!({"state": "answered"}))
        );
        assert_eq!(waited.status, 200);
        assert_eq!(
            json_of(&waited),
            json!({
                "state": "answered",
                "answers": {"Which color?": "Red", "Which sizes?": "S, M, XXL"},
                "reply": "",
                "source": "dashboard",
            })
        );
    }

    #[tokio::test]
    async fn wait_returns_the_open_state_when_the_wait_time_ends() {
        assert_eq!(WAIT_S, 25.0);
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ask_token: ASK_TOKEN.to_owned(),
            ..DashboardOptions::default()
        });
        let ask = harness.runtime.session_asks.create_question(
            "s1",
            "/w",
            questions().as_array().unwrap().clone(),
        );
        let address = serve_as(session_ask_routes_with(&state, 0.05), None).await;
        let bearer = format!("Bearer {ASK_TOKEN}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ];

        let waited = request(
            address,
            "POST",
            &format!("/session-ask/{}/wait", ask.id),
            &headers,
            b"{}",
        )
        .await;
        assert_eq!(waited.status, 200);
        assert_eq!(
            json_of(&waited),
            json!({"state": "open", "answers": {}, "reply": "", "source": null})
        );

        let polled = request(
            address,
            "POST",
            "/session-ask/channel",
            &headers,
            br#"{"session_id": "s1"}"#,
        )
        .await;
        assert_eq!(
            (polled.status, json_of(&polled)),
            (200, json!({"items": []}))
        );
    }

    #[tokio::test]
    async fn wait_returns_closed_when_the_session_closes() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        let wait_path = format!("/session-ask/{ask_id}/wait");

        let empty = json!({});
        let (waited, closed) = tokio::join!(fixture.hook_post(&wait_path, &empty), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture
                .hook_post("/session-ask/close", &json!({"session_id": "s1"}))
                .await
        });

        assert_eq!(
            (closed.status, json_of(&closed)),
            (200, json!({"closed": 1}))
        );
        assert_eq!(json_of(&waited)["state"], "closed");
        let again = fixture
            .hook_post("/session-ask/close", &json!({"session_id": "s1"}))
            .await;
        assert_eq!(json_of(&again), json!({"closed": 0}));
    }

    #[tokio::test]
    async fn wait_for_an_unknown_ask_is_404() {
        let fixture = Fixture::start().await;
        let reply = fixture
            .hook_post("/session-ask/nope/wait", &json!({}))
            .await;
        assert_error(&reply, 404, "unknown_ask", "Session ask not found");
    }

    #[tokio::test]
    async fn close_rejects_an_invalid_body_with_400() {
        let fixture = Fixture::start().await;
        for body in [
            json!({}),
            json!({"session_id": ""}),
            json!({"session_id": 4}),
            json!([]),
        ] {
            let reply = fixture.hook_post("/session-ask/close", &body).await;
            assert_eq!(reply.status, 400, "{body}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request");
        }
    }

    #[tokio::test]
    async fn a_dashboard_reply_wakes_the_wait_with_the_reply_text() {
        let fixture = Fixture::start().await;
        let created = create_reply(&fixture, "s1", json!({})).await;
        let ask_id = json_of(&created)["id"].as_str().unwrap().to_owned();

        let answered = fixture
            .browser_post(&answer_path(&ask_id), &json!({"reply": "yes"}))
            .await;
        assert_eq!(
            (answered.status, json_of(&answered)),
            (200, json!({"state": "answered"}))
        );

        let waited = fixture
            .hook_post(&format!("/session-ask/{ask_id}/wait"), &json!({}))
            .await;
        assert_eq!(
            json_of(&waited),
            json!({"state": "answered", "answers": {}, "reply": "yes", "source": "dashboard"})
        );
    }

    #[tokio::test]
    async fn answer_rejects_invalid_answers_with_400_and_the_ask_stays_open() {
        let fixture = Fixture::start().await;
        let cases = [
            (
                "unknown-label",
                json!({"Which color?": {"labels": ["Green"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "two-labels-single",
                json!({"Which color?": {"labels": ["Red", "Blue"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "no-input",
                json!({"Which color?": {"labels": [], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "blank-other",
                json!({"Which color?": {"labels": [], "other": "  "}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "missing-question",
                json!({"Which color?": {"labels": ["Red"], "other": ""}}),
            ),
            (
                "extra-question",
                json!({"Which color?": {"labels": ["Red"], "other": ""}, "Which sizes?": {"labels": ["S"]}, "Extra?": {"labels": ["x"]}}),
            ),
            (
                "not-object",
                json!({"Which color?": "Red", "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "label-type",
                json!({"Which color?": {"labels": [3], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
            (
                "other-type",
                json!({"Which color?": {"labels": ["Red"], "other": 5}, "Which sizes?": {"labels": ["S"], "other": ""}}),
            ),
        ];
        for (name, answers) in cases {
            let ask_id = create_question(&fixture).await;
            let reply = fixture
                .browser_post(&answer_path(&ask_id), &json!({"answers": answers}))
                .await;
            assert_eq!(reply.status, 400, "{name}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request", "{name}");
            let ask = fixture.harness.runtime.session_asks.get(&ask_id).unwrap();
            assert_eq!(ask.state, SessionAskState::Open, "{name}");
        }
    }

    #[tokio::test]
    async fn answer_accepts_other_text_alone_for_a_single_choice_question() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        let body = json!({"answers": {"Which color?": {"labels": [], "other": "Green"}, "Which sizes?": {"labels": ["M"]}}});

        let reply = fixture.browser_post(&answer_path(&ask_id), &body).await;

        assert_eq!(reply.status, 200, "{}", reply.body);
        let ask = fixture.harness.runtime.session_asks.get(&ask_id).unwrap();
        let answers: Vec<(&str, &str)> = ask
            .answers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(answers, [("Which color?", "Green"), ("Which sizes?", "M")]);
    }

    #[tokio::test]
    async fn an_answer_with_the_wrong_shape_for_the_ask_kind_is_400() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        let wrong = fixture
            .browser_post(&answer_path(&ask_id), &json!({"reply": "x"}))
            .await;
        assert_eq!(wrong.status, 400);
        let created = create_reply(&fixture, "s2", json!({})).await;
        let reply_id = json_of(&created)["id"].as_str().unwrap().to_owned();
        let blank = fixture
            .browser_post(&answer_path(&reply_id), &json!({"reply": " "}))
            .await;
        assert_eq!(blank.status, 400);
        let answers = fixture
            .browser_post(&answer_path(&reply_id), &json!({"answers": {}}))
            .await;
        assert_eq!(answers.status, 400);
    }

    #[tokio::test]
    async fn an_answer_for_an_unknown_ask_is_404() {
        let fixture = Fixture::start().await;
        let reply = fixture
            .browser_post(&answer_path("nope"), &json!({"reply": "x"}))
            .await;
        assert_error(&reply, 404, "unknown_ask", "Session ask not found");
    }

    #[tokio::test]
    async fn an_answer_for_a_closed_or_answered_ask_is_409() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        fixture
            .harness
            .runtime
            .session_asks
            .close_session("s1", None);
        let closed = fixture
            .browser_post(&answer_path(&ask_id), &valid_answers())
            .await;
        assert_error(&closed, 409, "ask_closed", "Session ask is closed");

        let second = create_question(&fixture).await;
        let first = fixture
            .browser_post(&answer_path(&second), &valid_answers())
            .await;
        assert_eq!(first.status, 200);
        let again = fixture
            .browser_post(&answer_path(&second), &valid_answers())
            .await;
        assert_eq!(again.status, 409);
    }

    #[tokio::test]
    async fn a_dashboard_post_without_the_dashboard_header_or_with_a_foreign_origin_is_403() {
        let fixture = Fixture::start().await;
        let ask_id = create_question(&fixture).await;
        let path = answer_path(&ask_id);
        let body = valid_answers().to_string();
        let origin = format!("http://{}", fixture.address);
        let cases: [(&str, Vec<(&str, &str)>); 3] = [
            (
                "header",
                vec![("Origin", origin.as_str()), ("X-Refract-Dashboard", "0")],
            ),
            (
                "origin",
                vec![
                    ("Origin", "http://evil.example"),
                    ("X-Refract-Dashboard", "1"),
                ],
            ),
            ("none", vec![]),
        ];
        for (name, extra) in cases {
            let reply = fixture.post_bytes(&path, body.as_bytes(), &extra).await;
            assert_eq!(reply.status, 403, "{name}: {}", reply.body);
        }
        let ask = fixture.harness.runtime.session_asks.get(&ask_id).unwrap();
        assert_eq!(ask.state, SessionAskState::Open);
    }

    #[tokio::test]
    async fn the_dashboard_list_rejects_a_foreign_origin_and_a_non_loopback_client() {
        let fixture = Fixture::start().await;
        let foreign = fixture
            .raw(
                "GET",
                "/dashboard/api/session-questions",
                &[("Origin", "http://evil.example")],
                b"",
            )
            .await;
        assert_eq!(foreign.status, 403);

        let remote = Fixture::start_as(Some("10.0.0.5".parse::<IpAddr>().unwrap())).await;
        assert_eq!(
            remote.get("/dashboard/api/session-questions").await.status,
            403
        );
    }

    #[tokio::test]
    async fn the_routes_answer_503_when_the_runtime_is_not_active() {
        let state = DashboardState::new(DashboardOptions {
            ask_token: ASK_TOKEN.to_owned(),
            ..DashboardOptions::default()
        });
        let address = serve_as(session_ask_routes(&state), None).await;
        let bearer = format!("Bearer {ASK_TOKEN}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ];

        let closed = request(
            address,
            "POST",
            "/session-ask/close",
            &headers,
            br#"{"session_id": "s"}"#,
        )
        .await;
        assert_eq!(closed.status, 503);
        let listed = request(address, "GET", "/dashboard/api/session-questions", &[], b"").await;
        assert_eq!(listed.status, 503);
    }
}
