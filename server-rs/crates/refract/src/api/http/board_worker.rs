//! Port of `server/src/refract/api/http/board_worker.py`: the worker-facing board routes `POST /board/prompt`,
//! `/board/context`, `/board/post`, `/board/handoff`, `/board/pull`, and `/board/diff`.
//!
//! Each request carries the job's ask token. The server derives the board, phase, agent, and author from the job that the
//! token belongs to, so a worker reads and posts only on its own board.

use std::sync::Arc;

use axum::Router;
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::api::http::common::{
    DashboardState, Req, error, handler, internal_server_error, json_response, loopback_route,
    map_orchestration_error, runtime_error, store_failure,
};
use crate::api::http::read_worker_body;
use crate::api::mcp::tools::project_catalog;
use crate::board_handoffs::{changed_payload, checkpoint_policy, diff_phase, handoff, pull};
use crate::checkpoints::CheckpointPolicy;
use crate::logging_setup::redact_text;
use crate::models::{ApiError, ErrorCode, JobView};
use crate::runtime::Runtime;
use crate::scheduling::asks::AskError;
use crate::store::board_views::{BoardView, PostView};
use crate::store::boards::{ContextQuery, MAX_POST_BYTES, NewPost};
use crate::store::py_strip;

const WORKER_POST_KINDS: [&str; 2] = ["note", "message"];
const CONTEXT_LIMIT: usize = 50;
/// A response lists at most this many paths and gives the total, so a large change stays small.
const LISTED_PATHS: usize = 100;

struct Caller {
    runtime: Arc<Runtime>,
    token: String,
    job: JobView,
    board: BoardView,
    body: Map<String, Value>,
}

/// The post as the API shows it: every field but `board_id`.
fn post_payload(post: &PostView) -> Value {
    let mut value = serde_json::to_value(post).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.remove("board_id");
    }
    value
}

fn invalid(message: &str) -> Response {
    error(message, 400, "invalid_request", "", "")
}

async fn caller(state: &DashboardState, request: &mut Req) -> Result<Caller, Response> {
    let Some(runtime) = state.runtime.clone() else {
        return Err(runtime_error());
    };
    let body = read_worker_body(request).await?;
    let Some(token) = body
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
    else {
        return Err(invalid("token must be a non-empty string"));
    };
    let job_id = match runtime.ask_registry.validate_token(&token, None) {
        Ok(job_id) => job_id,
        Err(AskError::Auth(_)) => return Err(error("Forbidden", 403, "forbidden", "", "")),
        Err(AskError::Store(failure)) => return Err(store_failure(&failure)),
        Err(_) => return Err(internal_server_error()),
    };
    let job = runtime
        .database
        .job(&job_id)
        .await
        .map_err(|failure| store_failure(&failure))?;
    let board = match job.as_ref().and_then(|job| job.board_id.as_deref()) {
        Some(board_id) => runtime
            .database
            .board_by_id(board_id)
            .await
            .map_err(|failure| store_failure(&failure))?,
        None => None,
    };
    match (job, board) {
        (Some(job), Some(board)) if job.phase.is_some() => Ok(Caller {
            runtime,
            token,
            job,
            board,
            body,
        }),
        _ => Err(error(
            "This job is not bound to a board phase.",
            409,
            "invalid_state",
            "",
            "",
        )),
    }
}

/// The phase number of the body, or None when it is absent and not required.
fn phase_number(body: &Map<String, Value>, required: bool) -> Result<Option<i64>, Response> {
    let value = body.get("phase").unwrap_or(&Value::Null);
    if value.is_null() && !required {
        return Ok(None);
    }
    match value.as_i64() {
        Some(number) if number >= 1 => Ok(Some(number)),
        _ => Err(invalid("phase must be a phase number from 1")),
    }
}

/// None when the job runs in a workspace, else the invalid_request response.
async fn in_workspace(caller: &Caller, action: &str) -> Result<(), Response> {
    let record = caller
        .runtime
        .database
        .job_record(&caller.job.id)
        .await
        .map_err(|failure| store_failure(&failure))?;
    let in_workspace = record
        .as_ref()
        .and_then(|record| record.get("workspace_root"))
        .and_then(Value::as_str)
        .is_some_and(|root| !root.is_empty());
    if in_workspace {
        return Ok(());
    }
    Err(error(
        &format!("This job does not run in a workspace, so it cannot {action}."),
        400,
        "invalid_request",
        "",
        "Only a phase job of a board that runs its phases in workspaces has a handoff and a pull.",
    ))
}

async fn policy(caller: &Caller) -> Result<CheckpointPolicy, ApiError> {
    let project = caller
        .runtime
        .database
        .project(&caller.board.project_id)
        .await
        .map_err(|failure| {
            failure
                .api_error()
                .cloned()
                .unwrap_or_else(|| ApiError::internal(failure.to_string()))
        })?;
    let Some(project) = project else {
        return Err(ApiError::new(
            ErrorCode::InvalidState,
            "The project of the board was removed.",
        )
        .with_next_action("Register the project again."));
    };
    let config = project_catalog(&caller.runtime, &project.root).await?;
    Ok(checkpoint_policy(&config))
}

fn capped<T: Clone>(items: &[T]) -> Vec<T> {
    items[..items.len().min(LISTED_PATHS)].to_vec()
}

fn phase_of(caller: &Caller) -> i64 {
    caller.job.phase.unwrap_or(0)
}

async fn prompt(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let post = match caller
        .runtime
        .database
        .last_post(&caller.board.id, caller.job.phase, "prompt")
        .await
    {
        Ok(post) => post,
        Err(failure) => return store_failure(&failure),
    };
    let Some(post) = post else {
        return error(
            &format!("Phase {} has no prompt post yet.", phase_of(&caller)),
            404,
            "not_found",
            "",
            "",
        );
    };
    json_response(
        &json!({"board": caller.board.slug, "phase": caller.job.phase, "post": post_payload(&post)}),
        200,
    )
}

async fn context(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let database = &caller.runtime.database;
    let job = &caller.job;
    let reader = format!("job:{}", job.id);
    let phase = phase_of(&caller);
    let depends_on = caller
        .board
        .phases
        .iter()
        .find(|item| item.number == phase)
        .map(|item| item.depends_on.clone())
        .unwrap_or_default();
    let targets = vec![
        reader.clone(),
        format!("phase:{phase}"),
        format!("role:{}", job.agent),
        "all".to_owned(),
    ];
    let after = match database.last_read(&caller.board.id, &reader).await {
        Ok(after) => after,
        Err(failure) => return store_failure(&failure),
    };
    let mut posts = match database
        .context_posts(
            &caller.board.id,
            ContextQuery {
                phase,
                depends_on,
                targets,
                after,
                limit: CONTEXT_LIMIT as i64 + 1,
            },
        )
        .await
    {
        Ok(posts) => posts,
        Err(failure) => return store_failure(&failure),
    };
    let more = posts.len() > CONTEXT_LIMIT;
    posts.truncate(CONTEXT_LIMIT);
    if let Some(last) = posts.last()
        && let Err(failure) = database.mark_read(&caller.board.id, &reader, last.id).await
    {
        return store_failure(&failure);
    }
    let shown: Vec<Value> = posts
        .iter()
        .filter(|post| post.author_job_id.as_deref() != Some(job.id.as_str()))
        .map(post_payload)
        .collect();
    json_response(
        &json!({"board": caller.board.slug, "posts": shown, "more": more}),
        200,
    )
}

async fn post(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let kind = caller.body.get("kind").and_then(Value::as_str);
    let text = caller.body.get("body").and_then(Value::as_str);
    let Some(kind) = kind.filter(|kind| WORKER_POST_KINDS.contains(kind)) else {
        return invalid("Workers can post only note or message.");
    };
    let Some(text) = text.filter(|text| !py_strip(text).is_empty()) else {
        return invalid("body must be a non-empty string");
    };
    if text.len() > MAX_POST_BYTES {
        return invalid(&format!(
            "body is above {MAX_POST_BYTES} bytes; post a shorter summary"
        ));
    }
    if text.contains(caller.token.as_str()) {
        return invalid("body must not contain the job token");
    }
    let mentions = match caller.body.get("mentions") {
        None => Some(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>(),
        Some(_) => None,
    };
    let Some(mentions) = mentions else {
        return invalid("mentions must be a list of strings");
    };
    let created = match caller
        .runtime
        .database
        .add_post(
            &caller.board.id,
            NewPost {
                phase: caller.job.phase,
                author_kind: "job".to_owned(),
                author_job_id: Some(caller.job.id.clone()),
                kind: kind.to_owned(),
                body: redact_text(text),
                mentions,
            },
        )
        .await
    {
        Ok(created) => created,
        Err(failure) => return store_failure(&failure),
    };
    caller.runtime.hub.publish("", "board");
    json_response(
        &json!({"post": {
            "id": created.id, "phase": created.phase, "kind": created.kind, "mentions": created.mentions,
        }}),
        200,
    )
}

async fn handoff_route(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if let Err(response) = in_workspace(&caller, "write a handoff").await {
        return response;
    }
    let result = async {
        let policy = policy(&caller).await?;
        handoff(
            &caller.runtime.database,
            &caller.board,
            phase_of(&caller),
            &policy,
            &caller.job.id,
        )
        .await
    }
    .await;
    let result = match result {
        Ok(result) => result,
        Err(failure) => return map_orchestration_error(&failure),
    };
    caller.runtime.hub.publish("", "board");
    json_response(
        &json!({
            "checkpoint": result.checkpoint.id, "files": result.checkpoint.files,
            "bytes": result.checkpoint.bytes, "post": result.post.id, "mentions": result.post.mentions,
            "outside_claims": capped(&result.outside_claims),
            "outside_claims_total": result.outside_claims.len(),
        }),
        200,
    )
}

async fn pull_route(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let from_phase = match phase_number(&caller.body, true) {
        Ok(Some(number)) => number,
        Ok(None) => return invalid("phase must be a phase number from 1"),
        Err(response) => return response,
    };
    if let Err(response) = in_workspace(&caller, "pull").await {
        return response;
    }
    let result = async {
        let policy = policy(&caller).await?;
        pull(
            &caller.runtime.database,
            &caller.board,
            phase_of(&caller),
            from_phase,
            &policy,
            true,
        )
        .await
    }
    .await;
    let result = match result {
        Ok(result) => result,
        Err(failure) => return map_orchestration_error(&failure),
    };
    caller.runtime.hub.publish("", "board");
    json_response(
        &json!({
            "pull": {"phase": caller.job.phase, "from_phase": from_phase, "checkpoint": result.checkpoint},
            "written": capped(&result.written), "written_total": result.written.len(),
        }),
        200,
    )
}

async fn diff_route(state: DashboardState, mut request: Req) -> Response {
    let caller = match caller(&state, &mut request).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let of_phase = match phase_number(&caller.body, false) {
        Ok(number) => number,
        Err(response) => return response,
    };
    if of_phase.is_none()
        && let Err(response) = in_workspace(&caller, "diff its workspace").await
    {
        return response;
    }
    let result = async {
        let policy = policy(&caller).await?;
        diff_phase(
            &caller.runtime.database,
            &caller.board,
            phase_of(&caller),
            of_phase,
            &policy,
        )
        .await
    }
    .await;
    let result = match result {
        Ok(result) => result,
        Err(failure) => return map_orchestration_error(&failure),
    };
    let changed = changed_payload(&result.changed);
    json_response(
        &json!({
            "patch_path": result.patch_path.to_string_lossy(), "changed": capped(&changed),
            "changed_total": changed.len(),
        }),
        200,
    )
}

pub fn board_worker_routes(state: &DashboardState) -> Router {
    let route = |function| loopback_route(state, vec![("POST", function)]);
    Router::new()
        .route("/board/prompt", route(handler(prompt)))
        .route("/board/context", route(handler(context)))
        .route("/board/post", route(handler(post)))
        .route("/board/handoff", route(handler(handoff_route)))
        .route("/board/pull", route(handler(pull_route)))
        .route("/board/diff", route(handler(diff_route)))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::api::http::test_fixture::{Fixture, assert_error, json_of};
    use crate::store::board_views::BoardView;

    struct World {
        fixture: Fixture,
        wave: BoardView,
        deps: BoardView,
        tokens: HashMap<&'static str, String>,
    }

    fn phase(number: i64, title: &str, depends_on: &[i64]) -> Value {
        json!({"number": number, "title": title, "files": [format!("f{number}")], "depends_on": depends_on})
    }

    async fn world() -> World {
        let fixture = Fixture::start().await;
        let database = fixture.harness.runtime.database.clone();
        let project = fixture.harness.project.id.clone();
        let wave = database
            .create_board(
                &project,
                "wave",
                vec![phase(1, "One", &[]), phase(2, "Two", &[])],
            )
            .await
            .unwrap();
        let deps = database
            .create_board(
                &project,
                "deps",
                vec![
                    phase(1, "One", &[]),
                    phase(2, "Two", &[]),
                    phase(3, "Three", &[1, 2]),
                    phase(4, "Four", &[]),
                ],
            )
            .await
            .unwrap();
        let mut tokens = HashMap::new();
        for (job_id, board, number) in [
            ("job-1", Some(&wave), 1),
            ("job-2", Some(&wave), 2),
            ("job-3", Some(&deps), 3),
            ("job-free", None, 0),
        ] {
            let (_, token) = match board {
                Some(board) => fixture.board_job(job_id, &board.id, number).await,
                None => fixture.running_job(job_id).await,
            };
            tokens.insert(job_id, token);
        }
        World {
            fixture,
            wave,
            deps,
            tokens,
        }
    }

    async fn add(
        world: &World,
        board: &BoardView,
        phase: Option<i64>,
        kind: &str,
        body: &str,
        mentions: &[&str],
        job: Option<&str>,
    ) -> i64 {
        world
            .fixture
            .harness
            .runtime
            .database
            .add_post(
                &board.id,
                NewPost {
                    phase,
                    author_kind: if job.is_none() { "coordinator" } else { "job" }.to_owned(),
                    author_job_id: job.map(str::to_owned),
                    kind: kind.to_owned(),
                    body: body.to_owned(),
                    mentions: mentions.iter().map(|item| (*item).to_owned()).collect(),
                },
            )
            .await
            .unwrap()
            .id
    }

    fn bodies(reply: &crate::api::mcp::app::test_http::Reply) -> Vec<String> {
        json_of(reply)["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|post| post["body"].as_str().unwrap().to_owned())
            .collect()
    }

    // ---- server/tests/api/test_http_board_worker.py ----

    #[tokio::test]
    async fn prompt_returns_the_latest_prompt_of_the_job_phase() {
        let world = world().await;
        let post = |token: &str| json!({"token": token});
        let reply = world
            .fixture
            .post("/board/prompt", &post(&world.tokens["job-1"]))
            .await;
        assert_error(&reply, 404, "not_found", "Phase 1 has no prompt post yet.");
        for text in ["first prompt", "second prompt"] {
            add(&world, &world.wave, Some(1), "prompt", text, &[], None).await;
        }
        add(
            &world,
            &world.wave,
            Some(2),
            "prompt",
            "phase two",
            &[],
            None,
        )
        .await;
        let reply = world
            .fixture
            .post("/board/prompt", &post(&world.tokens["job-1"]))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["board"], "wave");
        assert_eq!(body["phase"], 1);
        assert_eq!(body["post"]["body"], "second prompt");
        assert!(body["post"].get("board_id").is_none());
        let reply = world
            .fixture
            .post("/board/prompt", &post(&world.tokens["job-2"]))
            .await;
        assert_eq!(json_of(&reply)["post"]["body"], "phase two");
    }

    #[tokio::test]
    async fn routes_reject_bad_tokens_foreign_clients_and_unbound_jobs() {
        let world = world().await;
        for route in ["/board/prompt", "/board/context", "/board/post"] {
            let reply = world
                .fixture
                .post(route, &json!({"token": "unknown"}))
                .await;
            assert_error(&reply, 403, "forbidden", "Forbidden");
            let reply = world.fixture.post(route, &json!({})).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "token must be a non-empty string",
            );
            let reply = world
                .fixture
                .post(route, &json!({"token": world.tokens["job-free"]}))
                .await;
            assert_error(
                &reply,
                409,
                "invalid_state",
                "This job is not bound to a board phase.",
            );
        }
        let remote = Fixture::start_as(Some("192.0.2.10".parse().unwrap())).await;
        for route in ["/board/prompt", "/board/context", "/board/post"] {
            let reply = remote.post(route, &json!({"token": "x"})).await;
            assert_error(&reply, 403, "forbidden", "Forbidden");
        }
    }

    #[tokio::test]
    async fn post_limits_kinds_size_and_token_and_redacts_the_body() {
        let world = world().await;
        let token = world.tokens["job-1"].clone();
        let subscription = world.fixture.harness.runtime.hub.subscribe_all();
        let post = async |body: Value| world.fixture.post("/board/post", &body).await;
        for kind in [
            "prompt", "review", "decision", "status", "journal", "result", "question", "answer",
        ] {
            let reply = post(json!({"token": token, "kind": kind, "body": "x"})).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "Workers can post only note or message.",
            );
        }
        let big = "x".repeat(MAX_POST_BYTES + 1);
        let reply = post(json!({"token": token, "kind": "note", "body": big})).await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            &format!("body is above {MAX_POST_BYTES} bytes; post a shorter summary"),
        );
        let reply =
            post(json!({"token": token, "kind": "note", "body": format!("leak {token}")})).await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "body must not contain the job token",
        );
        assert!(!reply.body.contains(&token));
        let reply =
            post(json!({"token": token, "kind": "note", "body": "x", "mentions": ["phase:9"]}))
                .await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        let reply =
            post(json!({"token": token, "kind": "note", "body": "x", "mentions": "all"})).await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "mentions must be a list of strings",
        );
        let reply = post(json!({"token": token, "kind": "note", "body": "  "})).await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "body must be a non-empty string",
        );
        let database = &world.fixture.harness.runtime.database;
        let none = database
            .posts(&world.wave.id, crate::store::boards::PostQuery::default())
            .await
            .unwrap();
        assert!(none.is_empty());
        let reply = post(json!({
            "token": token, "kind": "message", "body": "api_key=abc123 done", "mentions": ["phase:2"],
            "author_kind": "coordinator", "phase": 2,
        }))
        .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["post"]["phase"], 1);
        assert_eq!(body["post"]["kind"], "message");
        assert_eq!(body["post"]["mentions"], json!(["phase:2"]));
        assert!(
            subscription
                .wait(Some(std::time::Duration::from_secs(1)))
                .await
        );
        assert!(
            subscription
                .drain()
                .contains(&(String::new(), "board".to_owned()))
        );
        let stored = database
            .posts(&world.wave.id, crate::store::boards::PostQuery::default())
            .await
            .unwrap();
        let seen: Vec<_> = stored
            .iter()
            .map(|post| {
                (
                    post.author_kind.as_str(),
                    post.author_job_id.as_deref(),
                    post.phase,
                    post.body.as_str(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [("job", Some("job-1"), Some(1), "api_key=[REDACTED] done")]
        );
    }

    #[tokio::test]
    async fn context_returns_the_pack_once_then_only_newer_posts() {
        let world = world().await;
        let (deps, token) = (&world.deps, world.tokens["job-3"].clone());
        let other = world
            .fixture
            .harness
            .runtime
            .database
            .create_board(
                &world.fixture.harness.project.id,
                "other",
                vec![phase(1, "One", &[])],
            )
            .await
            .unwrap();
        add(
            &world,
            &other,
            None,
            "decision",
            "other board decision",
            &["all"],
            None,
        )
        .await;
        let rows: [(Option<i64>, &str, &str, &[&str]); 15] = [
            (None, "decision", "global decision", &[]),
            (Some(3), "decision", "own phase decision", &[]),
            (Some(1), "decision", "phase one decision", &[]),
            (Some(1), "result", "old result one", &[]),
            (Some(1), "result", "new result one", &[]),
            (Some(2), "result", "result two", &[]),
            (Some(3), "result", "own result", &[]),
            (Some(4), "result", "unrelated result", &[]),
            (Some(3), "note", "own note", &[]),
            (Some(1), "note", "mentions phase three", &["phase:3"]),
            (Some(2), "message", "mentions worker role", &["role:worker"]),
            (
                Some(4),
                "message",
                "mentions job and all",
                &["job:job-3", "all"],
            ),
            (Some(4), "message", "mentions review role", &["role:review"]),
            (Some(3), "note", "own note to own phase", &["phase:3"]),
            (Some(3), "note", "unused", &[]),
        ];
        for (phase, kind, body, mentions) in &rows[..14] {
            add(&world, deps, *phase, kind, body, mentions, None).await;
        }
        let own = add(
            &world,
            deps,
            Some(3),
            "note",
            "from the job itself",
            &["phase:3"],
            Some("job-3"),
        )
        .await;
        let call = async || {
            world
                .fixture
                .post("/board/context", &json!({"token": token}))
                .await
        };
        let reply = call().await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["board"], "deps");
        assert_eq!(body["more"], false);
        assert_eq!(
            bodies(&reply),
            [
                "global decision",
                "own phase decision",
                "new result one",
                "result two",
                "mentions phase three",
                "mentions worker role",
                "mentions job and all",
                "own note to own phase",
            ]
        );
        assert!(body["posts"][0].get("board_id").is_none());
        let read = world
            .fixture
            .harness
            .runtime
            .database
            .last_read(&deps.id, "job:job-3")
            .await
            .unwrap();
        assert_eq!(read, own);
        let reply = call().await;
        assert_eq!(
            (
                reply.status,
                bodies(&reply),
                json_of(&reply)["more"].clone()
            ),
            (200, vec![], json!(false))
        );
        add(
            &world,
            deps,
            Some(3),
            "note",
            "ignored later note",
            &[],
            None,
        )
        .await;
        add(
            &world,
            deps,
            Some(2),
            "result",
            "newer result two",
            &[],
            None,
        )
        .await;
        add(
            &world,
            deps,
            Some(1),
            "decision",
            "later phase one decision",
            &[],
            None,
        )
        .await;
        add(
            &world,
            deps,
            None,
            "decision",
            "later global decision",
            &[],
            None,
        )
        .await;
        assert_eq!(
            bodies(&call().await),
            ["newer result two", "later global decision"]
        );
    }

    #[tokio::test]
    async fn context_pages_at_50_posts_and_reports_more() {
        let world = world().await;
        let token = world.tokens["job-3"].clone();
        for index in 0..55 {
            add(
                &world,
                &world.deps,
                None,
                "decision",
                &format!("decision {index}"),
                &[],
                None,
            )
            .await;
        }
        let call = async || {
            world
                .fixture
                .post("/board/context", &json!({"token": token}))
                .await
        };
        let reply = call().await;
        let (count, more) = (bodies(&reply).len(), json_of(&reply)["more"].clone());
        assert_eq!((count, more), (50, json!(true)));
        assert_eq!(bodies(&reply)[0], "decision 0");
        let reply = call().await;
        assert_eq!(
            (bodies(&reply).len(), json_of(&reply)["more"].clone()),
            (5, json!(false))
        );
        assert_eq!(bodies(&reply)[0], "decision 50");
        let reply = call().await;
        assert_eq!(
            (bodies(&reply), json_of(&reply)["more"].clone()),
            (vec![], json!(false))
        );
    }

    #[tokio::test]
    async fn board_read_route_is_removed() {
        let world = world().await;
        let reply = world
            .fixture
            .post("/board/read", &json!({"token": world.tokens["job-1"]}))
            .await;
        assert_eq!(reply.status, 404);
    }

    #[tokio::test]
    async fn handoff_pull_and_diff_need_a_workspace_job() {
        let world = world().await;
        let token = &world.tokens["job-1"];
        let recovery = "Only a phase job of a board that runs its phases in workspaces has a handoff and a pull.";
        let cases = [
            (
                "/board/handoff",
                json!({"token": token}),
                "This job does not run in a workspace, so it cannot write a handoff.",
            ),
            (
                "/board/pull",
                json!({"token": token, "phase": 2}),
                "This job does not run in a workspace, so it cannot pull.",
            ),
            (
                "/board/diff",
                json!({"token": token}),
                "This job does not run in a workspace, so it cannot diff its workspace.",
            ),
        ];
        for (route, body, message) in cases {
            let reply = world.fixture.post(route, &body).await;
            assert_error(&reply, 400, "invalid_request", message);
            assert_eq!(json_of(&reply)["recovery"], recovery);
        }
        for body in [
            json!({"token": token}),
            json!({"token": token, "phase": 0}),
            json!({"token": token, "phase": true}),
            json!({"token": token, "phase": "2"}),
        ] {
            let reply = world.fixture.post("/board/pull", &body).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "phase must be a phase number from 1",
            );
        }
        let reply = world
            .fixture
            .post("/board/diff", &json!({"token": token, "phase": 0}))
            .await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "phase must be a phase number from 1",
        );
    }

    fn encoded(root: &str) -> String {
        serde_urlencoded::to_string([("root", root)]).unwrap()
    }

    #[tokio::test]
    async fn mentions_route_starts_at_the_newest_post_and_returns_coordinator_mentions() {
        let world = world().await;
        let root = world.fixture.harness.project.root.clone();
        let query = encoded(&root);
        let database = &world.fixture.harness.runtime.database;
        let job_post = |phase, job: &str, kind: &str, body: String, mentions: Vec<String>| {
            database.add_post(
                &world.wave.id,
                NewPost {
                    phase: Some(phase),
                    author_kind: "job".to_owned(),
                    author_job_id: Some(job.to_owned()),
                    kind: kind.to_owned(),
                    body,
                    mentions,
                },
            )
        };
        job_post(
            1,
            "job-1",
            "note",
            "old".into(),
            vec!["role:coordinator".into()],
        )
        .await
        .unwrap();
        let reply = world
            .fixture
            .get(&format!("/dashboard/api/mentions?{query}"))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(json_of(&reply), json!({"posts": [], "newest": 1}));
        job_post(
            2,
            "job-2",
            "message",
            "other".into(),
            vec!["phase:1".into()],
        )
        .await
        .unwrap();
        let long = format!("need\n{}", "x".repeat(200));
        job_post(2, "job-2", "message", long, vec!["role:coordinator".into()])
            .await
            .unwrap();
        let reply = world
            .fixture
            .get(&format!("/dashboard/api/mentions?{query}&after=1"))
            .await;
        let body = json_of(&reply);
        assert_eq!(body["newest"], 3);
        let head = format!("need {}", "x".repeat(115));
        assert_eq!(
            body["posts"],
            json!([{"board": "wave", "id": 3, "phase": 2, "kind": "message", "author": "job:job-2", "head": head}])
        );
        let reply = world
            .fixture
            .get(&format!("/dashboard/api/mentions?{query}&after=x"))
            .await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "root, target, or after is invalid.",
        );
        let reply = world
            .fixture
            .get(&format!("/dashboard/api/mentions?{query}&target=bad"))
            .await;
        assert_eq!(reply.status, 400);
        let reply = world.fixture.get("/dashboard/api/mentions").await;
        assert_eq!(reply.status, 400);
        let missing = encoded(&format!("{root}/missing"));
        let reply = world
            .fixture
            .get(&format!("/dashboard/api/mentions?{missing}&after=0"))
            .await;
        assert_eq!(json_of(&reply), json!({"posts": [], "newest": 0}));
        let reply = world
            .fixture
            .raw(
                "GET",
                &format!("/dashboard/api/mentions?{query}"),
                &[("Origin", "https://example.invalid")],
                b"",
            )
            .await;
        assert_eq!(reply.status, 403);
    }
}
