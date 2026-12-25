//! Port of `server/src/refract/api/http/boards.py`: the dashboard board routes: the board list, one board, a phase
//! journal, a checkpoint diff, and mentions for `refract watch`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use axum::Router;
use axum::response::Response;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::api::http::common::{
    DashboardState, Req, api_error_unchanged, api_json_response, api_runtime,
    check_same_origin_get, dashboard_route, handler, internal_server_error, store_failure,
};
use crate::api::http::repos::normcase;
use crate::board_handoffs::checkpoint_store;
use crate::checkpoints::{CheckpointError, diff};
use crate::runtime::Runtime;
use crate::store::board_views::BoardView;
use crate::store::boards::PostQuery;
use crate::store::{py_is_space, utf8_prefix};

const MENTION_HEAD_CHARS: usize = 120;
const MAX_PATCH_BYTES: usize = 256 * 1024;
const MAX_PAGE_POSTS: i64 = 500;
/// The default page of the mention query.
const MENTION_LIMIT: i64 = 50;
const NOTHING: &str = "Nothing was changed.";

static MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:phase:[1-9][0-9]{0,3}|job:[A-Za-z0-9-]{1,64}|role:[a-z0-9-]{1,32}|all)\z")
        .unwrap()
});

fn not_found(message: &str) -> Response {
    api_error_unchanged(message, 404, "not_found", NOTHING)
}

fn invalid(message: &str) -> Response {
    api_error_unchanged(message, 400, "invalid_request", NOTHING)
}

/// Python `str.isdecimal` for ASCII digits, as a number. A value above `i64::MAX` saturates.
fn decimal(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(text.parse::<i64>().unwrap_or(i64::MAX))
}

/// The value of a post or checkpoint row without `board_id`.
fn without_board_id<T: serde::Serialize>(item: &T) -> Value {
    let mut value = serde_json::to_value(item).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.remove("board_id");
    }
    value
}

async fn roots(runtime: &Runtime) -> Result<HashMap<String, String>, Response> {
    match runtime.database.projects().await {
        Ok(projects) => Ok(projects
            .into_iter()
            .map(|project| (project.id, project.root))
            .collect()),
        Err(failure) => Err(store_failure(&failure)),
    }
}

fn summary(board: &BoardView, roots: &HashMap<String, String>) -> Map<String, Value> {
    let current = board
        .state
        .get("current_phase")
        .cloned()
        .unwrap_or(Value::Null);
    let phase = board.phases.iter().find(|item| match &current {
        Value::Number(number) => number
            .as_f64()
            .is_some_and(|number| number == item.number as f64),
        _ => false,
    });
    let mut map = Map::new();
    map.insert("id".into(), json!(board.id));
    map.insert(
        "project".into(),
        json!(roots.get(&board.project_id).map_or("", String::as_str)),
    );
    map.insert("slug".into(), json!(board.slug));
    map.insert("status".into(), json!(board.status));
    map.insert("current_phase".into(), current);
    map.insert("updated_at".into(), json!(board.updated_at));
    map.insert(
        "current_phase_title".into(),
        phase.map_or(Value::Null, |item| json!(item.title)),
    );
    map.insert(
        "phases_done".into(),
        json!(
            board
                .phases
                .iter()
                .filter(|item| item.status == "done")
                .count()
        ),
    );
    map.insert("phases_total".into(), json!(board.phases.len()));
    map
}

async fn boards(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let roots = match roots(&runtime).await {
        Ok(roots) => roots,
        Err(response) => return response,
    };
    let listed = match runtime.database.boards(None).await {
        Ok(listed) => listed,
        Err(failure) => return store_failure(&failure),
    };
    let items: Vec<Value> = listed
        .iter()
        .map(|board| Value::Object(summary(board, &roots)))
        .collect();
    api_json_response(&json!({"boards": items}))
}

async fn board(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let raw_after = request.query("after").unwrap_or_else(|| "0".to_owned());
    let raw_limit = request.query("limit").unwrap_or_else(|| "200".to_owned());
    let (Some(after), Some(limit)) = (decimal(&raw_after), decimal(&raw_limit)) else {
        return invalid(&format!(
            "after must be an integer from 0, and limit an integer from 1 to {MAX_PAGE_POSTS}."
        ));
    };
    if !(1..=MAX_PAGE_POSTS).contains(&limit) {
        return invalid(&format!(
            "after must be an integer from 0, and limit an integer from 1 to {MAX_PAGE_POSTS}."
        ));
    }
    let database = &runtime.database;
    let found = match database.board_by_id(request.param("board_id")).await {
        Ok(found) => found,
        Err(failure) => return store_failure(&failure),
    };
    let Some(board) = found else {
        return not_found("Board does not exist.");
    };
    let roots = match roots(&runtime).await {
        Ok(roots) => roots,
        Err(response) => return response,
    };
    let posts = match database
        .posts(
            &board.id,
            PostQuery {
                phase: None,
                after,
                limit,
                mention_targets: None,
                kind: None,
            },
        )
        .await
    {
        Ok(posts) => posts,
        Err(failure) => return store_failure(&failure),
    };
    let checkpoints = match database.checkpoints(&board.id).await {
        Ok(checkpoints) => checkpoints,
        Err(failure) => return store_failure(&failure),
    };
    let board_jobs = match database.board_jobs(&board.id).await {
        Ok(jobs) => jobs,
        Err(failure) => return store_failure(&failure),
    };
    let mut detail = summary(&board, &roots);
    detail.insert("revision".into(), json!(board.revision));
    detail.insert("state".into(), Value::Object(board.state.clone()));
    detail.insert(
        "phases".into(),
        serde_json::to_value(&board.phases).unwrap_or(Value::Null),
    );
    let claims: Map<String, Value> = board
        .claims
        .iter()
        .map(|(number, paths)| (number.to_string(), json!(paths)))
        .collect();
    detail.insert("claims".into(), Value::Object(claims));
    detail.insert("created_at".into(), json!(board.created_at));
    let next_after = posts.last().map_or(after, |post| post.id);
    api_json_response(&json!({
        "board": detail,
        "checkpoints": checkpoints.iter().map(without_board_id).collect::<Vec<_>>(),
        "posts": posts.iter().map(without_board_id).collect::<Vec<_>>(),
        "jobs": board_jobs,
        "next_after": next_after,
    }))
}

async fn board_diff(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let database = &runtime.database;
    let found = match database.board_by_id(request.param("board_id")).await {
        Ok(found) => found,
        Err(failure) => return store_failure(&failure),
    };
    let Some(board) = found else {
        return not_found("Board does not exist.");
    };
    let mut shas = Vec::new();
    for key in ["base", "target"] {
        let id = request.query(key).unwrap_or_default();
        let row = match database.checkpoint(&id).await {
            Ok(row) => row,
            Err(failure) => return store_failure(&failure),
        };
        match row {
            Some(row) if row.board_id == board.id => shas.push(row.manifest_sha),
            _ => return not_found(&format!("Checkpoint {key} is not on this board.")),
        }
    }
    let store = checkpoint_store(database, &board.project_id);
    let outcome =
        tokio::task::spawn_blocking(move || diff(&store, &shas[0], &shas[1], None, &[], false))
            .await;
    let result = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(CheckpointError::Missing(_))) => {
            return api_error_unchanged(
                "Checkpoint data is missing from the store.",
                409,
                "invalid_state",
                NOTHING,
            );
        }
        Ok(Err(failure)) => {
            tracing::error!(event = "dashboard.diff_failed", error = %failure, "A board diff failed");
            return internal_server_error();
        }
        Err(_) => return internal_server_error(),
    };
    let data = result.patch.as_bytes();
    let truncated = data.len() > MAX_PATCH_BYTES;
    let patch = if truncated {
        utf8_prefix(&data[..MAX_PATCH_BYTES]).to_owned()
    } else {
        result.patch.clone()
    };
    let changed: Vec<Value> = result
        .changed
        .iter()
        .map(|item| json!({"path": item.path, "status": item.status.as_str(), "binary": item.binary}))
        .collect();
    api_json_response(&json!({"changed": changed, "patch": patch, "truncated": truncated}))
}

async fn journal(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let phase = match decimal(request.param("phase")) {
        Some(phase) if phase >= 1 => phase,
        _ => return invalid("phase must be an integer from 1."),
    };
    let database = &runtime.database;
    let found = match database.board_by_id(request.param("board_id")).await {
        Ok(found) => found,
        Err(failure) => return store_failure(&failure),
    };
    let Some(board) = found else {
        return not_found("Board does not exist.");
    };
    if board.phases.iter().all(|item| item.number != phase) {
        return not_found("Phase does not exist on this board.");
    }
    match database.phase_journal(&board.id, phase).await {
        Ok(row) => api_json_response(&Value::Object(row)),
        Err(failure) => store_failure(&failure),
    }
}

/// The text with each run of whitespace as one space, cut to `MENTION_HEAD_CHARS` characters.
fn head(body: &str) -> String {
    let joined = body
        .split(py_is_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    joined.chars().take(MENTION_HEAD_CHARS).collect()
}

/// `os.path.normcase(str(Path(root)))`: the path with repeated separators, `.` parts, and a trailing separator removed.
fn path_key(root: &str) -> String {
    let normal: PathBuf = Path::new(root).components().collect();
    normcase(&normal.to_string_lossy())
}

async fn mentions(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let root = request.query("root").unwrap_or_default();
    let target = request
        .query("target")
        .unwrap_or_else(|| "role:coordinator".to_owned());
    let after = request.query("after");
    let after_number = after.as_deref().map(decimal);
    if root.is_empty() || !MENTION.is_match(&target) || matches!(after_number, Some(None)) {
        return api_error_unchanged(
            "root, target, or after is invalid.",
            400,
            "invalid_request",
            NOTHING,
        );
    }
    let database = &runtime.database;
    let projects = match database.projects().await {
        Ok(projects) => projects,
        Err(failure) => return store_failure(&failure),
    };
    let wanted = path_key(&root);
    let Some(project) = projects.iter().find(|item| path_key(&item.root) == wanted) else {
        return api_json_response(&json!({"posts": [], "newest": 0}));
    };
    let (found, newest) = match database
        .project_mentions(&project.id, &target, after_number.flatten(), MENTION_LIMIT)
        .await
    {
        Ok(result) => result,
        Err(failure) => return store_failure(&failure),
    };
    let posts: Vec<Value> = found
        .iter()
        .map(|(slug, post)| {
            json!({
                "board": slug, "id": post.id, "phase": post.phase, "kind": post.kind,
                "author": match &post.author_job_id {
                    None => post.author_kind.clone(),
                    Some(job_id) => format!("job:{job_id}"),
                },
                "head": head(&post.body),
            })
        })
        .collect();
    api_json_response(&json!({"posts": posts, "newest": newest}))
}

pub fn board_routes(state: &DashboardState) -> Router {
    let get = |function| dashboard_route(state, true, vec![("GET", function)]);
    Router::new()
        .route("/dashboard/api/boards", get(handler(boards)))
        .route(
            "/dashboard/api/boards/{board_id}/diff",
            get(handler(board_diff)),
        )
        .route(
            "/dashboard/api/boards/{board_id}/phases/{phase}/journal",
            get(handler(journal)),
        )
        .route("/dashboard/api/boards/{board_id}", get(handler(board)))
        .route("/dashboard/api/mentions", get(handler(mentions)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::http::test_fixture::{Fixture, assert_error, json_of};
    use crate::checkpoints::{CaptureOptions, CheckpointPolicy, capture};
    use crate::store::boards::NewCheckpoint;
    use crate::store::jobs::NewHostJob;

    struct World {
        fixture: Fixture,
        board: BoardView,
        base: String,
        target: String,
    }

    async fn world(second: &str) -> World {
        let fixture = Fixture::start().await;
        let runtime = fixture.harness.runtime.clone();
        let database = &runtime.database;
        let project = fixture.harness.project.clone();
        let root = std::path::PathBuf::from(&project.root);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        let phases =
            vec![json!({"number": 1, "title": "One", "files": ["a.txt"], "depends_on": []})];
        let board = database
            .create_board(&project.id, "wave", phases)
            .await
            .unwrap();
        let state = json!({"current_phase": 1, "next_action": "Execute Phase 1"});
        database
            .write_board_state(&board.id, 1, None, Some(state))
            .await
            .unwrap();
        database
            .set_claims(&board.id, 2, vec![(1, vec!["a.txt".to_owned()])], false)
            .await
            .unwrap();
        let store = checkpoint_store(database, &project.id);
        let policy = CheckpointPolicy::new(1 << 20, 1 << 20, Vec::new());
        let first = capture(&root, &store, &policy, &CaptureOptions::default()).unwrap();
        std::fs::write(root.join("a.txt"), second).unwrap();
        let next = capture(&root, &store, &policy, &CaptureOptions::default()).unwrap();
        let mut ids = Vec::new();
        for (label, taken) in [("base", &first), ("accepted", &next)] {
            let row = database
                .add_checkpoint(
                    &board.id,
                    NewCheckpoint {
                        phase: Some(1),
                        label: label.to_owned(),
                        manifest_sha: taken.manifest_sha.clone(),
                        files: taken.files as i64,
                        bytes: taken.bytes as i64,
                        ..NewCheckpoint::default()
                    },
                )
                .await
                .unwrap();
            ids.push(row.id);
        }
        for (kind, body) in [("prompt", "Do **phase one**."), ("note", "Done.")] {
            fixture
                .post_on(&board.id, 1, kind, body, &["phase:1"])
                .await;
        }
        let board = database.board_by_id(&board.id).await.unwrap().unwrap();
        World {
            fixture,
            board,
            base: ids[0].clone(),
            target: ids[1].clone(),
        }
    }

    // ---- server/tests/api/test_http_boards.py ----

    #[tokio::test]
    async fn boards_lists_every_board_with_its_project() {
        let world = world("two\n").await;
        let reply = world.fixture.get("/dashboard/api/boards").await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let body = json_of(&reply);
        let updated = body["boards"][0]["updated_at"].clone();
        assert_eq!(
            body["boards"],
            json!([{
                "id": world.board.id, "project": world.fixture.harness.project.root, "slug": "wave",
                "status": "ACTIVE", "current_phase": 1, "updated_at": updated, "current_phase_title": "One",
                "phases_done": 0, "phases_total": 1,
            }])
        );
    }

    #[tokio::test]
    async fn board_returns_state_phases_claims_checkpoints_and_a_post_page() {
        let world = world("two\n").await;
        let path = format!("/dashboard/api/boards/{}", world.board.id);
        let body = json_of(&world.fixture.get(&path).await);
        assert_eq!(
            body["board"]["state"],
            json!({"current_phase": 1, "next_action": "Execute Phase 1"})
        );
        assert_eq!(body["board"]["revision"], 3);
        assert_eq!(body["board"]["phases"][0]["number"], 1);
        assert_eq!(body["board"]["claims"], json!({"1": ["a.txt"]}));
        let ids: Vec<&Value> = body["checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["id"])
            .collect();
        assert_eq!(ids, [&json!(world.base), &json!(world.target)]);
        assert!(body["checkpoints"][0].get("board_id").is_none());
        let kinds: Vec<&Value> = body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["kind"])
            .collect();
        assert_eq!(kinds, ["prompt", "note"]);
        assert_eq!(body["next_after"], body["posts"][1]["id"]);
        assert_eq!(body["jobs"], json!([]));
        let first = body["posts"][0]["id"].as_i64().unwrap();
        let page = json_of(
            &world
                .fixture
                .get(&format!("{path}?after={first}&limit=1"))
                .await,
        );
        assert_eq!(page["posts"].as_array().unwrap().len(), 1);
        assert_eq!(page["posts"][0]["body"], "Done.");
        for query in [
            "limit=0",
            "limit=501",
            "limit=x",
            "after=x",
            "after=-1",
            "limit=",
        ] {
            let reply = world.fixture.get(&format!("{path}?{query}")).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "after must be an integer from 0, and limit an integer from 1 to 500.",
            );
        }
        let reply = world.fixture.get("/dashboard/api/boards/missing").await;
        assert_error(&reply, 404, "not_found", "Board does not exist.");
        let empty = json_of(&world.fixture.get(&format!("{path}?after=999")).await);
        assert_eq!(
            (empty["posts"].clone(), empty["next_after"].clone()),
            (json!([]), json!(999))
        );
    }

    #[tokio::test]
    async fn board_diff_returns_the_patch() {
        let world = world("two\n").await;
        let path = format!(
            "/dashboard/api/boards/{}/diff?base={}&target={}",
            world.board.id, world.base, world.target
        );
        let reply = world.fixture.get(&path).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(
            body["changed"],
            json!([{"path": "a.txt", "status": "modified", "binary": false}])
        );
        let patch = body["patch"].as_str().unwrap();
        assert!(patch.contains("-one") && patch.contains("+two"), "{patch}");
        assert_eq!(body["truncated"], false);
        for query in [
            format!("base=missing&target={}", world.target),
            format!("base={}&target=missing", world.base),
            format!("target={}", world.target),
        ] {
            let reply = world
                .fixture
                .get(&format!(
                    "/dashboard/api/boards/{}/diff?{query}",
                    world.board.id
                ))
                .await;
            assert_eq!(reply.status, 404, "{query}");
            assert_eq!(json_of(&reply)["code"], "not_found");
        }
        let reply = world
            .fixture
            .get(&format!(
                "/dashboard/api/boards/nope/diff?{}",
                &path[path.find('?').unwrap() + 1..]
            ))
            .await;
        assert_error(&reply, 404, "not_found", "Board does not exist.");
    }

    #[tokio::test]
    async fn board_diff_cuts_the_patch_at_the_limit_on_a_character_edge() {
        // Multi-byte characters, so the cut at the byte limit must not split one of them.
        let second = "é".repeat(200_000);
        let world = world(&second).await;
        let path = format!(
            "/dashboard/api/boards/{}/diff?base={}&target={}",
            world.board.id, world.base, world.target
        );
        let body = json_of(&world.fixture.get(&path).await);
        assert_eq!(body["truncated"], true);
        let patch = body["patch"].as_str().unwrap();
        assert!(
            patch.len() <= MAX_PATCH_BYTES && patch.len() > MAX_PATCH_BYTES - 4,
            "{}",
            patch.len()
        );
        assert!(patch.starts_with("--- "), "{}", &patch[..20]);
    }

    #[tokio::test]
    async fn a_missing_checkpoint_store_is_a_409() {
        let world = world("two\n").await;
        let database = &world.fixture.harness.runtime.database;
        let store = checkpoint_store(database, &world.fixture.harness.project.id);
        std::fs::remove_dir_all(&store).unwrap();
        let path = format!(
            "/dashboard/api/boards/{}/diff?base={}&target={}",
            world.board.id, world.base, world.target
        );
        let reply = world.fixture.get(&path).await;
        assert_error(
            &reply,
            409,
            "invalid_state",
            "Checkpoint data is missing from the store.",
        );
        assert_eq!(json_of(&reply)["unchanged"], "Nothing was changed.");
    }

    #[tokio::test]
    async fn journal_route_returns_the_phase_journal_of_the_database() {
        let world = world("two\n").await;
        let database = &world.fixture.harness.runtime.database;
        database
            .open_host_job(
                NewHostJob {
                    job_id: "job-host".to_owned(),
                    project_id: world.fixture.harness.project.id.clone(),
                    agent: "worker".to_owned(),
                    session: "s".to_owned(),
                    prompt: "x".to_owned(),
                    plan_json: "{}".to_owned(),
                    board_id: world.board.id.clone(),
                    phase: 1,
                    ..NewHostJob::default()
                },
                "sonnet",
            )
            .await
            .unwrap();
        let reply = world
            .fixture
            .get(&format!(
                "/dashboard/api/boards/{}/phases/1/journal",
                world.board.id
            ))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let body = json_of(&reply);
        let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["jobs", "phase", "posts"]);
        assert_eq!(body["phase"]["number"], 1);
        assert_eq!(body["phase"]["base_checkpoint"], Value::Null);
        assert_eq!(body["phase"]["impl_checkpoint"], Value::Null);
        assert_eq!(body["phase"]["claims"], json!(["a.txt"]));
        let job = &body["jobs"][0];
        let seen = (
            &job["id"],
            &job["agent"],
            &job["state"],
            &job["target"],
            &job["model"],
        );
        assert_eq!(
            seen,
            (
                &json!("job-host"),
                &json!("worker"),
                &json!("running"),
                &json!("host"),
                &json!("sonnet")
            )
        );
        assert_eq!(body["jobs"].as_array().unwrap().len(), 1);
        let posts: Vec<(&Value, &Value, &Value)> = body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|post| (&post["kind"], &post["first_line"], &post["mentions"]))
            .collect();
        assert_eq!(
            posts,
            [
                (
                    &json!("prompt"),
                    &json!("Do **phase one**."),
                    &json!(["phase:1"])
                ),
                (&json!("note"), &json!("Done."), &json!(["phase:1"])),
            ]
        );
        assert!(body["posts"][0].get("body").is_none());
        let direct = database.phase_journal(&world.board.id, 1).await.unwrap();
        assert_eq!(body, Value::Object(direct));
    }

    #[tokio::test]
    async fn journal_route_rejects_an_unknown_board_phase_or_a_bad_number() {
        let world = world("two\n").await;
        let fixture = &world.fixture;
        let reply = fixture
            .get("/dashboard/api/boards/missing/phases/1/journal")
            .await;
        assert_error(&reply, 404, "not_found", "Board does not exist.");
        let reply = fixture
            .get(&format!(
                "/dashboard/api/boards/{}/phases/9/journal",
                world.board.id
            ))
            .await;
        assert_error(
            &reply,
            404,
            "not_found",
            "Phase does not exist on this board.",
        );
        for number in ["0", "abc", "-1"] {
            let reply = fixture
                .get(&format!(
                    "/dashboard/api/boards/{}/phases/{number}/journal",
                    world.board.id
                ))
                .await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "phase must be an integer from 1.",
            );
        }
        let reply = fixture
            .raw(
                "GET",
                &format!("/dashboard/api/boards/{}/phases/1/journal", world.board.id),
                &[("Origin", "https://example.invalid")],
                b"",
            )
            .await;
        assert_eq!(reply.status, 403);
    }

    #[tokio::test]
    async fn board_routes_reject_a_foreign_origin() {
        let world = world("two\n").await;
        for path in [
            "/dashboard/api/boards".to_owned(),
            format!("/dashboard/api/boards/{}", world.board.id),
            format!("/dashboard/api/boards/{}/diff", world.board.id),
        ] {
            let reply = world
                .fixture
                .raw("GET", &path, &[("Origin", "https://example.invalid")], b"")
                .await;
            assert_eq!(reply.status, 403, "{path}");
            assert_eq!(json_of(&reply)["code"], "csrf_rejected");
        }
    }

    #[test]
    fn head_joins_words_and_cuts_at_120_characters() {
        assert_eq!(head("need\n  more\ttext"), "need more text");
        assert_eq!(head(&"é".repeat(200)).chars().count(), 120);
        assert_eq!(head(""), "");
    }

    #[test]
    fn path_key_drops_repeated_and_trailing_separators() {
        let sep = std::path::MAIN_SEPARATOR;
        let plain = path_key(&format!("{sep}a{sep}b"));
        assert_eq!(path_key(&format!("{sep}a{sep}{sep}b{sep}")), plain);
        assert_eq!(path_key(&format!("{sep}a{sep}.{sep}b")), plain);
    }
}
