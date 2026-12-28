//! The dashboard pages and the read API routes, and the router that joins every
//! dashboard route.
//!
//! The pages come from the dashboard bundle that is embedded in the binary. A route reads no file outside the bundle: the
//! lookup key is a key of the embedded list, so a path such as `/dashboard/assets/../index.html` finds nothing.

use std::collections::HashMap;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use indexmap::IndexMap;
use rust_embed::RustEmbed;
use serde_json::{Map, Value, json};

use crate::api::http::actions::{action_routes, submit_from_job};
use crate::api::http::auth::auth_routes;
use crate::api::http::common::{
    DashboardState, NOTHING_MODIFIED, Req, api_error_unchanged, api_fallback, api_json_response,
    api_runtime, dashboard_route, handler, store_failure,
};
use crate::api::http::events::event_routes;
use crate::api::http::overview::get_overview;
use crate::api::http::repos::{REMOVED_WORKTREES_GROUP, repo_compare_key};
use crate::models::TERMINAL_STATES;
use crate::store::StoreError;
use crate::store::jobs::{MAX_SEARCH_LENGTH, SummaryFilter};

/// The built dashboard. `debug-embed` embeds it in debug builds too, so a test and a release binary serve the same files.
#[derive(RustEmbed)]
#[folder = "dashboard"]
struct Bundle;

const OUTPUT_PAGE: i64 = 500;
const LIVE_JOBS_LIMIT: i64 = 50;
const LIVE_LATEST_LIMIT: i64 = 3;
const LIVE_TEXT_LIMIT: usize = 200;

// ---- Python reading of query values ------------------------------------------------------------------------------

/// `int(text)` of Python: surrounding spaces, a sign, digits, and single underscores between digits.
pub fn python_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (negative, digits) = match trimmed.as_bytes().first()? {
        b'-' => (true, &trimmed[1..]),
        b'+' => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let bytes = digits.as_bytes();
    if bytes.is_empty()
        || !bytes[0].is_ascii_digit()
        || !bytes[bytes.len() - 1].is_ascii_digit()
        || digits.contains("__")
        || !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if negative { -value } else { value })
}

// ---- repo options ------------------------------------------------------------------------------------------------

struct RepoOptions {
    repos: Vec<Value>,
    project_ids_by_repo: HashMap<String, Vec<String>>,
    removed_project_ids: Vec<String>,
    unmapped: bool,
}

/// Group `options.projects` into `options.repos` and map repo compare keys to project IDs.
fn build_repo_options(
    state: &DashboardState,
    projects: &[Value],
    show_removed: bool,
) -> RepoOptions {
    struct Worktree {
        project_id: String,
        root: String,
        branch: String,
        removed: bool,
    }
    let mut groups: IndexMap<String, (String, Vec<Worktree>)> = IndexMap::new();
    let mut project_ids_by_repo: HashMap<String, Vec<String>> = HashMap::new();
    let mut removed_project_ids = Vec::new();
    let mut unmapped = false;

    for project in projects {
        let root = project.get("root").and_then(Value::as_str).unwrap_or("");
        let project_id = project.get("id").and_then(Value::as_str).unwrap_or("");
        let info = if root.is_empty() {
            None
        } else {
            state.repos.lookup(root)
        };
        let (repo_root, branch, removed) = match info {
            None => {
                if !root.is_empty() {
                    unmapped = true;
                }
                (root.to_owned(), String::new(), false)
            }
            Some(info) => (info.repo_root, info.branch, info.removed),
        };
        let is_removed = removed || repo_compare_key(&repo_root) == REMOVED_WORKTREES_GROUP;
        if is_removed {
            removed_project_ids.push(project_id.to_owned());
            if !show_removed {
                continue;
            }
        }
        let key = repo_compare_key(&repo_root);
        groups
            .entry(key.clone())
            .or_insert_with(|| (repo_root, Vec::new()))
            .1
            .push(Worktree {
                project_id: project_id.to_owned(),
                root: root.to_owned(),
                branch,
                removed,
            });
        project_ids_by_repo
            .entry(key)
            .or_default()
            .push(project_id.to_owned());
    }

    let mut ordered: Vec<(String, (String, Vec<Worktree>))> = groups.into_iter().collect();
    ordered.sort_by(|left, right| {
        (left.1.0 == REMOVED_WORKTREES_GROUP, &left.1.0)
            .cmp(&(right.1.0 == REMOVED_WORKTREES_GROUP, &right.1.0))
    });
    let mut repos = Vec::new();
    for (repo_key, (repo_root, mut worktrees)) in ordered {
        worktrees.sort_by(|left, right| {
            (
                left.removed,
                repo_compare_key(&left.root) != repo_key,
                &left.root,
                &left.project_id,
            )
                .cmp(&(
                    right.removed,
                    repo_compare_key(&right.root) != repo_key,
                    &right.root,
                    &right.project_id,
                ))
        });
        let worktrees: Vec<Value> = worktrees
            .into_iter()
            .map(|worktree| {
                json!({
                    "project_id": worktree.project_id,
                    "root": worktree.root,
                    "branch": worktree.branch,
                    "removed": worktree.removed,
                })
            })
            .collect();
        repos.push(json!({"root": repo_root, "worktrees": worktrees}));
    }
    RepoOptions {
        repos,
        project_ids_by_repo,
        removed_project_ids,
        unmapped,
    }
}

/// Attach `repo_root`, `branch`, and `removed` to each job summary or detail. True if any root was unmapped.
fn annotate_job_repos(state: &DashboardState, jobs: &mut [Map<String, Value>]) -> bool {
    let mut unmapped = false;
    for job in jobs {
        let root = job
            .get("project_root")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let info = if root.is_empty() {
            None
        } else {
            state.repos.lookup(&root)
        };
        match info {
            None => {
                if !root.is_empty() {
                    unmapped = true;
                }
                job.insert("repo_root".to_owned(), Value::Null);
                job.insert("branch".to_owned(), Value::Null);
                job.insert("removed".to_owned(), Value::Null);
            }
            Some(info) => {
                job.insert("repo_root".to_owned(), json!(info.repo_root));
                job.insert("branch".to_owned(), json!(info.branch));
                job.insert("removed".to_owned(), json!(info.removed));
            }
        }
    }
    unmapped
}

// ---- read routes -------------------------------------------------------------------------------------------------

fn invalid(message: &str) -> Response {
    api_error_unchanged(message, 400, "invalid_request", NOTHING_MODIFIED)
}

async fn jobs(state: DashboardState, request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let mut limit = 100;
    if let Some(text) = request.query("limit").filter(|text| !text.is_empty()) {
        match python_int(&text) {
            None => return invalid("limit must be an integer"),
            Some(value) if value <= 0 || value > 200 => {
                return invalid("limit must be between 1 and 200");
            }
            Some(value) => limit = value,
        }
    }
    let present = |name: &str| request.query(name).filter(|value| !value.is_empty());
    let project_id = present("project");
    let repo = present("repo");
    if repo.is_some() && project_id.is_some() {
        return invalid("Cannot combine repo and project filters");
    }
    let q = present("q");
    if q.as_ref()
        .is_some_and(|q| q.chars().count() > MAX_SEARCH_LENGTH)
    {
        return invalid(&format!("q must be at most {MAX_SEARCH_LENGTH} characters"));
    }
    let show_dismissed = request.query("show_dismissed").as_deref() == Some("1");
    let show_removed = request.query("show_removed").as_deref() == Some("1");
    let mut options = match runtime.database.job_filter_options().await {
        Ok(options) => options,
        Err(error) => return store_failure(&error),
    };
    let projects = options
        .get("projects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let grouped = build_repo_options(&state, &projects, show_removed);
    let project_ids = repo.as_deref().map(|repo| {
        grouped
            .project_ids_by_repo
            .get(&repo_compare_key(repo))
            .cloned()
            .unwrap_or_default()
    });
    let filter = SummaryFilter {
        state: present("state"),
        project_id,
        agent: present("agent"),
        target: present("target"),
        q,
        cursor: present("cursor"),
        limit,
        project_ids,
        show_dismissed,
        excluded_project_ids: (!show_removed).then(|| grouped.removed_project_ids.clone()),
    };
    let (mut summaries, next_cursor) = match runtime.database.job_summaries(filter).await {
        Ok(result) => result,
        Err(StoreError::Invalid(message)) => return invalid(&message),
        Err(error) => return store_failure(&error),
    };
    if annotate_job_repos(&state, &mut summaries) || grouped.unmapped {
        state.signal_repo_refresh();
    }
    options.insert("repos".to_owned(), Value::Array(grouped.repos));
    api_json_response(&json!({
        "jobs": summaries,
        "next_cursor": next_cursor,
        "options": options,
    }))
}

fn unknown_job() -> Response {
    api_error_unchanged("Job not found", 404, "unknown_job", NOTHING_MODIFIED)
}

async fn job_detail(state: DashboardState, request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let job_id = request.param("job_id");
    let mut detail = match runtime.database.job_detail(job_id).await {
        Ok(Some(detail)) => detail,
        Ok(None) => return unknown_job(),
        Err(error) => return store_failure(&error),
    };
    let pending = match runtime.ask_registry.get_pending(job_id).await {
        Ok(pending) => pending,
        Err(error) => return store_failure(&error),
    };
    detail.insert(
        "pending_question".to_owned(),
        pending.map_or(
            Value::Null,
            |pending| json!({"question_id": pending.question_id, "text": pending.text}),
        ),
    );
    if annotate_job_repos(&state, std::slice::from_mut(&mut detail)) {
        state.signal_repo_refresh();
    }
    api_json_response(&Value::Object(detail))
}

async fn job_output(state: DashboardState, request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let job_id = request.param("job_id");
    let job = match runtime.database.job_record(job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => return unknown_job(),
        Err(error) => return store_failure(&error),
    };
    let mut after = 0;
    if let Some(text) = request.query("after").filter(|text| !text.is_empty()) {
        match python_int(&text) {
            None => return invalid("after must be an integer"),
            Some(value) if value < 0 => return invalid("after must be a non-negative integer"),
            Some(value) => after = value,
        }
    }
    // The store reader stops at `jobs.events_committed`, so lines past the cursor are never served.
    let (events, last_seq, has_more, available) = match runtime
        .database
        .read_stream(job_id, after, OUTPUT_PAGE)
        .await
    {
        Ok(result) => result,
        Err(error) => return store_failure(&error),
    };
    let state_text = job.get("state").and_then(Value::as_str).unwrap_or("");
    api_json_response(&json!({
        "events": events,
        "next": last_seq,
        "has_more": has_more,
        "available": available,
        "state": state_text,
        "terminal": TERMINAL_STATES.iter().any(|state| state.as_str() == state_text),
    }))
}

async fn targets(state: DashboardState, _request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let views = match runtime.targets().await {
        Ok(views) => views,
        Err(error) => return crate::api::http::common::map_orchestration_error(&error),
    };
    api_json_response(&json!({
        "targets": views,
        "config": runtime.config_health(),
    }))
}

fn live_event(event: &Map<String, Value>) -> Value {
    let text = match event.get("data") {
        Some(Value::String(text)) => text.clone(),
        other => serde_json::to_string(other.unwrap_or(&Value::Null)).unwrap_or_default(),
    };
    let kind = match event.get("kind") {
        Some(Value::String(kind)) => kind.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    };
    json!({
        "seq": event.get("seq").cloned().unwrap_or(Value::Null),
        "ts": event.get("ts").cloned().unwrap_or(Value::Null),
        "kind": kind,
        "text": text.chars().take(LIVE_TEXT_LIMIT).collect::<String>(),
    })
}

async fn live(state: DashboardState, _request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let counts = match runtime.database.active_job_counts().await {
        Ok(counts) => counts,
        Err(error) => return store_failure(&error),
    };
    let rows = match runtime.database.live_jobs(LIVE_JOBS_LIMIT).await {
        Ok(rows) => rows,
        Err(error) => return store_failure(&error),
    };
    let mut live_jobs = Vec::new();
    for mut row in rows {
        let job_id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let pending = match runtime.ask_registry.get_pending(&job_id).await {
            Ok(pending) => pending.is_some(),
            Err(error) => return store_failure(&error),
        };
        let committed = row.get("events_committed").and_then(Value::as_i64);
        let tail = match runtime
            .database
            .tail_stream(&job_id, LIVE_LATEST_LIMIT, committed)
            .await
        {
            Ok(tail) => tail,
            Err(error) => return store_failure(&error),
        };
        row.insert("pending_question".to_owned(), Value::Bool(pending));
        row.insert(
            "latest".to_owned(),
            Value::Array(tail.iter().map(live_event).collect()),
        );
        live_jobs.push(Value::Object(row));
    }
    api_json_response(&json!({
        "generated_at": crate::config::inspection::utc_now(),
        "counts": {"queued": counts.queued, "running": counts.running},
        "jobs": live_jobs,
    }))
}

async fn overview(state: DashboardState, _request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let signal = {
        let state = state.clone();
        move || state.signal_repo_refresh()
    };
    match get_overview(
        &runtime.database,
        &runtime.ask_registry,
        None,
        Some(&runtime.progress_board),
        Some(&state.repos),
        Some(&signal),
    )
    .await
    {
        Ok(value) => api_json_response(&value),
        Err(error) => store_failure(&error),
    }
}

async fn quotas(state: DashboardState, request: Req) -> Response {
    if let Err(response) = api_runtime(&state) {
        return response;
    }
    let monitor = state.quotas.clone();
    let force = request.query("refresh").as_deref() == Some("1");
    let reads = crate::api::http::common::QUOTA_PROVIDERS
        .iter()
        .map(|(provider, _)| {
            let monitor = monitor.clone();
            let provider = (*provider).to_owned();
            tokio::task::spawn_blocking(move || monitor.read(&provider, force))
        });
    let mut providers = Vec::new();
    for read in futures_util::future::join_all(reads).await {
        match read {
            Ok(entry) => providers.push(entry),
            Err(_) => return crate::api::http::common::internal_server_error(),
        }
    }
    api_json_response(&json!({
        "probing": monitor.probing_enabled(),
        "providers": providers,
        "poll_interval_s": monitor.ttl_s(),
    }))
}

async fn update(state: DashboardState, _request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let latest = if state.updates.update_check_disabled() {
        None
    } else {
        let (updates, home) = (state.updates.clone(), runtime.config.home.clone());
        tokio::task::spawn_blocking(move || updates.read_update_status(&home))
            .await
            .unwrap_or(None)
    };
    api_json_response(&json!({"update_available": latest.is_some(), "latest_version": latest}))
}

async fn api_fallback_route(_state: DashboardState, _request: Req) -> Response {
    api_fallback()
}

// ---- the bundle --------------------------------------------------------------------------------------------------

fn plain_status(status: u16) -> Response {
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::NOT_FOUND);
    response
}

/// The content type that Python `mimetypes` and Starlette give a file, with the charset of a text type.
fn content_type_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "text/plain; charset=utf-8",
    }
}

fn embedded_response(request: &Req, key: &str, cache_control: &'static str) -> Response {
    let Some(file) = Bundle::get(key) else {
        return plain_status(404);
    };
    let hash: String = file
        .metadata
        .sha256_hash()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let etag = format!("\"{hash}\"");
    let mut response = Response::new(axum::body::Body::empty());
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if request.header("if-none-match").is_some_and(|supplied| {
        supplied.split(',').any(|candidate| {
            candidate.trim().trim_start_matches("W/") == etag || candidate.trim() == "*"
        })
    }) {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        return response;
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_of(key)),
    );
    *response.body_mut() = axum::body::Body::from(file.data.into_owned());
    response
}

async fn app_shell(_state: DashboardState, request: Req) -> Response {
    embedded_response(&request, "index.html", "no-cache")
}

/// True for the part of an asset path after `/dashboard/assets/` that names a file inside the bundle: relative, with no empty,
/// dot, or dot-dot segment, no backslash, no drive letter, and no NUL.
fn safe_relative(relative: &str) -> bool {
    !relative.is_empty()
        && !relative.contains(['\\', '\0', ':'])
        && relative
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

async fn app_asset(_state: DashboardState, request: Req) -> Response {
    let relative = request.param("path").to_owned();
    if !safe_relative(&relative) {
        return plain_status(404);
    }
    embedded_response(
        &request,
        &format!("assets/{relative}"),
        "public, max-age=31536000, immutable",
    )
}

/// The pages of the bundle. They need no session, so a remote browser can load the login page.
fn app_routes(state: &DashboardState) -> Router {
    let shell = || dashboard_route(state, false, vec![("GET", handler(app_shell))]);
    let asset = || dashboard_route(state, false, vec![("GET", handler(app_asset))]);
    Router::new()
        .route("/dashboard/assets", asset())
        .route("/dashboard/assets/", asset())
        .route("/dashboard/assets/{*path}", asset())
        .route("/dashboard", shell())
        .route("/dashboard/", shell())
        .route("/dashboard/{*path}", shell())
}

fn api_routes(state: &DashboardState) -> Router {
    let get = |function| dashboard_route(state, true, vec![("GET", function)]);
    // The fallback answers each method of an unknown path, and each method that a route does not support.
    let fallback = || dashboard_route(state, true, vec![("*", handler(api_fallback_route))]);
    Router::new()
        .route("/dashboard/api/live", get(handler(live)))
        .route("/dashboard/api/overview", get(handler(overview)))
        .route("/dashboard/api/quotas", get(handler(quotas)))
        .route(
            "/dashboard/api/jobs",
            dashboard_route(
                state,
                true,
                vec![("POST", handler(submit_from_job)), ("GET", handler(jobs))],
            ),
        )
        .route(
            "/dashboard/api/jobs/{job_id}/output",
            get(handler(job_output)),
        )
        .route("/dashboard/api/jobs/{job_id}", get(handler(job_detail)))
        .route("/dashboard/api/targets", get(handler(targets)))
        .route("/dashboard/api/update", get(handler(update)))
        .route("/dashboard/api", fallback())
        .route("/dashboard/api/", fallback())
        .route("/dashboard/api/{*rest}", fallback())
}

/// The router of the dashboard: the login routes, the actions, the events, the read routes, and the bundle.
pub fn dashboard_router(state: DashboardState) -> Router {
    Router::new()
        .merge(auth_routes(&state))
        .merge(action_routes(&state))
        .merge(event_routes(&state))
        .merge(api_routes(&state))
        .merge(crate::api::http::additional_routes(&state))
        .merge(app_routes(&state))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::api::http::common::test_util::serve_as;
    use crate::api::http::common::{DashboardOptions, QuotaMonitor};
    use crate::api::http::repos::RepoInfo;
    use crate::api::mcp::app::test_http::{Reply, request};
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::scheduling::updates::UpdateSource;
    use crate::store::jobs::NewJob;
    use crate::updater::ReleaseUpdates;

    async fn fixture() -> (Harness, DashboardState, SocketAddr) {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ..DashboardOptions::default()
        });
        let address = serve_as(dashboard_router(state.clone()), None).await;
        (harness, state, address)
    }

    async fn get(address: SocketAddr, path: &str) -> Reply {
        request(address, "GET", path, &[], b"").await
    }

    fn json_of(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("not JSON: {}", reply.body))
    }

    fn asset_names() -> Vec<String> {
        Bundle::iter()
            .map(|name| name.into_owned())
            .filter(|name| name.starts_with("assets/"))
            .collect()
    }

    #[test]
    fn python_int_reads_like_int() {
        for (text, expected) in [
            ("5", Some(5)),
            (" 7 ", Some(7)),
            ("+3", Some(3)),
            ("-2", Some(-2)),
            ("1_000", Some(1000)),
        ] {
            assert_eq!(python_int(text), expected, "{text}");
        }
        for text in [
            "",
            "abc",
            "1.5",
            "1__0",
            "_1",
            "1_",
            "--1",
            "-",
            "0x10",
            "9999999999999999999999",
        ] {
            assert_eq!(python_int(text), None, "{text}");
        }
    }

    #[tokio::test]
    async fn the_jobs_route_validates_its_query() {
        let (_harness, _state, address) = fixture().await;
        for (query, message) in [
            ("limit=abc", "limit must be an integer"),
            ("limit=0", "limit must be between 1 and 200"),
            ("limit=201", "limit must be between 1 and 200"),
            ("limit=-1", "limit must be between 1 and 200"),
            (
                "repo=a&project=b",
                "Cannot combine repo and project filters",
            ),
        ] {
            let reply = get(address, &format!("/dashboard/api/jobs?{query}")).await;
            assert_eq!(reply.status, 400, "{query}");
            let body = json_of(&reply);
            assert_eq!(body["error"], message, "{query}");
            assert_eq!(body["code"], "invalid_request");
            assert_eq!(body["unchanged"], "Nothing was modified.");
        }
        let long = "x".repeat(MAX_SEARCH_LENGTH + 1);
        let reply = get(address, &format!("/dashboard/api/jobs?q={long}")).await;
        assert_eq!(reply.status, 400);
        assert_eq!(
            json_of(&reply)["error"],
            format!("q must be at most {MAX_SEARCH_LENGTH} characters")
        );
        for query in ["limit=200", "limit=", "limit=1&q=abc&state=queued"] {
            assert_eq!(
                get(address, &format!("/dashboard/api/jobs?{query}"))
                    .await
                    .status,
                200,
                "{query}"
            );
        }
    }

    #[tokio::test]
    async fn the_jobs_route_lists_a_submitted_job_with_options() {
        let (harness, _state, address) = fixture().await;
        let job_id = harness.submit("do the work").await;
        let reply = get(address, "/dashboard/api/jobs").await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let body = json_of(&reply);
        assert_eq!(body["jobs"][0]["id"], job_id);
        assert_eq!(body["jobs"][0]["state"], "queued");
        assert_eq!(body["next_cursor"], Value::Null);
        for key in ["repos", "projects", "agents", "targets", "states"] {
            assert!(body["options"].get(key).is_some(), "options.{key}");
        }
        let reply = get(address, "/dashboard/api/jobs?state=failed").await;
        assert_eq!(json_of(&reply)["jobs"], json!([]));
    }

    #[tokio::test]
    async fn the_job_routes_answer_404_for_an_unknown_job() {
        let (_harness, _state, address) = fixture().await;
        for path in [
            "/dashboard/api/jobs/nope",
            "/dashboard/api/jobs/nope/output",
        ] {
            let reply = get(address, path).await;
            assert_eq!(reply.status, 404, "{path}");
            let body = json_of(&reply);
            assert_eq!(body["code"], "unknown_job");
            assert_eq!(body["error"], "Job not found");
        }
    }

    #[tokio::test]
    async fn the_detail_and_output_routes_describe_a_queued_job() {
        let (harness, _state, address) = fixture().await;
        let job_id = harness.submit("do the work").await;
        let reply = get(address, &format!("/dashboard/api/jobs/{job_id}")).await;
        assert_eq!(reply.status, 200);
        let body = json_of(&reply);
        assert_eq!(body["id"], job_id);
        assert_eq!(body["pending_question"], Value::Null);
        let reply = get(address, &format!("/dashboard/api/jobs/{job_id}/output")).await;
        assert_eq!(reply.status, 200);
        let body = json_of(&reply);
        assert_eq!(body["events"], json!([]));
        assert_eq!(body["has_more"], false);
        assert_eq!(body["state"], "queued");
        assert_eq!(body["terminal"], false);
        for key in ["next", "available"] {
            assert!(body.get(key).is_some(), "{key}");
        }
    }

    #[tokio::test]
    async fn the_output_route_checks_the_after_parameter() {
        let (harness, _state, address) = fixture().await;
        let job_id = harness.submit("do the work").await;
        for (after, status, message) in [
            ("x", 400, Some("after must be an integer")),
            ("-1", 400, Some("after must be a non-negative integer")),
            ("1.5", 400, Some("after must be an integer")),
            ("", 200, None),
            ("0", 200, None),
            ("99", 200, None),
        ] {
            let reply = get(
                address,
                &format!("/dashboard/api/jobs/{job_id}/output?after={after}"),
            )
            .await;
            assert_eq!(reply.status, status, "after={after}");
            if let Some(message) = message {
                assert_eq!(json_of(&reply)["error"], message);
            }
        }
    }

    #[tokio::test]
    async fn the_read_routes_answer_with_their_shapes() {
        let (harness, _state, address) = fixture().await;
        harness.submit("do the work").await;
        let live = json_of(&get(address, "/dashboard/api/live").await);
        assert_eq!(live["counts"]["queued"], 1);
        assert!(live["generated_at"].is_string());
        let targets = json_of(&get(address, "/dashboard/api/targets").await);
        assert!(targets["targets"].is_array());
        assert!(targets.get("config").is_some());
        let quotas = json_of(&get(address, "/dashboard/api/quotas").await);
        assert_eq!(quotas["probing"], false);
        assert_eq!(quotas["providers"].as_array().unwrap().len(), 3);
        assert_eq!(quotas["providers"][0]["status"], "disabled");
        let update = json_of(&get(address, "/dashboard/api/update").await);
        assert_eq!(
            update,
            json!({"update_available": false, "latest_version": null})
        );
        let overview = json_of(&get(address, "/dashboard/api/overview").await);
        assert_eq!(overview["counts"], json!({"running": 0, "queued": 1}));
        assert!(overview["now"].is_string());
    }

    #[tokio::test]
    async fn an_unknown_api_path_or_wrong_method_answers_the_json_404() {
        let (_harness, _state, address) = fixture().await;
        for (method, path) in [
            ("GET", "/dashboard/api/nowhere"),
            ("GET", "/dashboard/api"),
            ("GET", "/dashboard/api/"),
            ("POST", "/dashboard/api/live"),
            ("DELETE", "/dashboard/api/jobs/x"),
            ("PUT", "/dashboard/api/deep/er/path"),
        ] {
            let reply = request(address, method, path, &[], b"").await;
            assert_eq!(reply.status, 404, "{method} {path}");
            assert_eq!(reply.header("content-type"), Some("application/json"));
            let body = json_of(&reply);
            assert_eq!(body["code"], "not_found");
            assert_eq!(body["recovery"], "Check the API URL.");
        }
    }

    #[tokio::test]
    async fn the_shell_serves_index_html_for_the_root_and_deep_links() {
        let (_harness, _state, address) = fixture().await;
        let index = Bundle::get("index.html").unwrap();
        for path in [
            "/dashboard",
            "/dashboard/",
            "/dashboard/jobs/abc",
            "/dashboard/boards/x/y",
        ] {
            let reply = get(address, path).await;
            assert_eq!(reply.status, 200, "{path}");
            assert_eq!(
                reply.header("content-type"),
                Some("text/html; charset=utf-8")
            );
            assert_eq!(reply.header("cache-control"), Some("no-cache"));
            assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
            assert_eq!(reply.body.as_bytes(), &index.data[..], "{path}");
        }
    }

    #[tokio::test]
    async fn an_asset_has_its_type_an_immutable_cache_and_an_etag() {
        let (_harness, _state, address) = fixture().await;
        let names = asset_names();
        assert!(!names.is_empty(), "the bundle has no assets");
        let script = names
            .iter()
            .find(|name| name.ends_with(".js"))
            .expect("a script");
        let reply = get(address, &format!("/dashboard/{script}")).await;
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(
            reply.header("cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        let etag = reply.header("etag").unwrap().to_owned();
        let reply = request(
            address,
            "GET",
            &format!("/dashboard/{script}"),
            &[("If-None-Match", etag.as_str())],
            b"",
        )
        .await;
        assert_eq!(reply.status, 304);
        assert_eq!(reply.body, "");
        let missing = get(address, "/dashboard/assets/missing.js").await;
        assert_eq!(missing.status, 404);
    }

    #[tokio::test]
    async fn no_path_serves_a_file_outside_the_embedded_bundle() {
        let (_harness, _state, address) = fixture().await;
        // The bundle keys name files below the bundle folder only.
        for name in Bundle::iter() {
            assert!(safe_relative(name.as_ref()), "{name}");
        }
        let secret_dir = tempfile::tempdir().unwrap();
        let secret = secret_dir.path().join("secret.txt");
        std::fs::write(&secret, "TOP-SECRET-CONTENT").unwrap();
        let absolute = secret.to_string_lossy().replace('\\', "/");
        let encoded_absolute = absolute.replace('/', "%2F");
        let backslash = secret.to_string_lossy().replace('\\', "%5C");
        let first_asset = asset_names().remove(0);
        let name = first_asset.trim_start_matches("assets/").to_owned();
        let paths = vec![
            "/dashboard/assets/../index.html".to_owned(),
            "/dashboard/assets/../../index.html".to_owned(),
            "/dashboard/assets/%2e%2e/index.html".to_owned(),
            "/dashboard/assets/%2E%2E%2Findex.html".to_owned(),
            "/dashboard/assets/..%2findex.html".to_owned(),
            "/dashboard/assets/..%5cindex.html".to_owned(),
            "/dashboard/assets/.%2e/index.html".to_owned(),
            "/dashboard/assets/./index.html".to_owned(),
            format!("/dashboard/assets/../assets/{name}"),
            format!("/dashboard/assets//{name}"),
            format!("/dashboard/assets/{absolute}"),
            format!("/dashboard/assets/{encoded_absolute}"),
            format!("/dashboard/assets/{backslash}"),
            "/dashboard/assets/%00".to_owned(),
            "/dashboard/assets/C:/Windows/win.ini".to_owned(),
            "/dashboard/assets/..%00/index.html".to_owned(),
            "/dashboard/assets".to_owned(),
            "/dashboard/assets/".to_owned(),
            "/dashboard/assets/sub/".to_owned(),
        ];
        for path in paths {
            let reply = get(address, &path).await;
            assert_eq!(reply.status, 404, "{path}");
            assert!(!reply.body.contains("TOP-SECRET-CONTENT"), "{path}");
            assert!(!reply.body.contains("<html"), "{path}");
        }
        // The same name inside the bundle is served.
        assert_eq!(
            get(address, &format!("/dashboard/assets/{name}"))
                .await
                .status,
            200
        );
    }

    #[tokio::test]
    async fn a_client_that_is_not_loopback_is_refused_without_remote_access() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ..DashboardOptions::default()
        });
        let remote = serve_as(dashboard_router(state), Some(IpAddr::from([10, 0, 0, 9]))).await;
        for path in [
            "/dashboard",
            "/dashboard/assets/x.js",
            "/dashboard/api/jobs",
            "/dashboard/api/nowhere",
            "/dashboard/api/events",
        ] {
            let reply = get(remote, path).await;
            assert_eq!(reply.status, 403, "{path}");
        }
    }

    #[tokio::test]
    async fn a_loopback_client_with_a_foreign_host_header_is_refused() {
        let (_harness, _state, address) = fixture().await;
        for path in ["/dashboard", "/dashboard/api/jobs"] {
            let reply = request(address, "GET", path, &[("Host", "rebind.example:80")], b"").await;
            assert_eq!(reply.status, 403, "{path}");
        }
    }

    #[tokio::test]
    async fn remote_mode_serves_the_pages_without_a_session_and_the_api_with_one() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            remote_access: true,
            login_token: "login-secret".to_owned(),
            ..DashboardOptions::default()
        });
        let remote = serve_as(
            dashboard_router(state.clone()),
            Some(IpAddr::from([10, 0, 0, 9])),
        )
        .await;
        assert_eq!(get(remote, "/dashboard").await.status, 200);
        assert_eq!(get(remote, "/dashboard/api/jobs").await.status, 401);
        assert_eq!(get(remote, "/dashboard/api/nowhere").await.status, 401);
        let cookie = format!("refract_session={}", state.sessions.create());
        let reply = request(
            remote,
            "GET",
            "/dashboard/api/jobs",
            &[("Cookie", cookie.as_str())],
            b"",
        )
        .await;
        assert_eq!(reply.status, 200);
    }

    #[tokio::test]
    async fn a_daemon_without_a_runtime_answers_503() {
        let address = serve_as(dashboard_router(DashboardState::default()), None).await;
        for path in [
            "/dashboard/api/jobs",
            "/dashboard/api/live",
            "/dashboard/api/overview",
            "/dashboard/api/targets",
        ] {
            let reply = get(address, path).await;
            assert_eq!(reply.status, 503, "{path}");
            assert_eq!(json_of(&reply)["code"], "runtime_unavailable");
        }
    }

    // ---- the access rule over every route ------------------------------------------------------------------------

    const LOGIN_TOKEN: &str = "login-secret";
    const REMOTE_HOST: &str = "203.0.113.9:8765";

    /// Who may call a route from another host.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Access {
        /// Remote mode only, without a session.
        Public,
        /// Remote mode with a session.
        Session,
        /// Never: a worker, hook, or daemon route.
        Loopback,
    }

    /// Every route of `dashboard_router`, as its pattern, its method, and its access.
    const ROUTES: &[(&str, &str, Access)] = {
        use Access::{Loopback, Public, Session};
        &[
            ("/dashboard", "GET", Public),
            ("/dashboard/", "GET", Public),
            ("/dashboard/{*path}", "GET", Public),
            ("/dashboard/assets", "GET", Public),
            ("/dashboard/assets/", "GET", Public),
            ("/dashboard/assets/{*path}", "GET", Public),
            ("/dashboard/api/login", "POST", Public),
            ("/dashboard/api/logout", "POST", Public),
            ("/dashboard/api/session", "GET", Public),
            ("/dashboard/api", "GET", Session),
            ("/dashboard/api/", "GET", Session),
            ("/dashboard/api/{*rest}", "GET", Session),
            ("/dashboard/api/live", "GET", Session),
            ("/dashboard/api/overview", "GET", Session),
            ("/dashboard/api/quotas", "GET", Session),
            ("/dashboard/api/jobs", "POST", Session),
            ("/dashboard/api/jobs/{job_id}", "GET", Session),
            ("/dashboard/api/jobs/{job_id}/output", "GET", Session),
            ("/dashboard/api/jobs/{job_id}/cancel", "POST", Session),
            ("/dashboard/api/jobs/{job_id}/dismiss", "POST", Session),
            ("/dashboard/api/jobs/{job_id}/answer", "POST", Session),
            ("/dashboard/api/progress/close", "POST", Session),
            ("/dashboard/api/targets", "GET", Session),
            ("/dashboard/api/update", "GET", Session),
            ("/dashboard/api/events", "GET", Session),
            ("/dashboard/api/stats", "GET", Session),
            ("/dashboard/api/memory", "GET", Session),
            ("/dashboard/api/boards", "GET", Session),
            ("/dashboard/api/boards/{board_id}", "GET", Session),
            ("/dashboard/api/boards/{board_id}/diff", "GET", Session),
            (
                "/dashboard/api/boards/{board_id}/phases/{phase}/journal",
                "GET",
                Session,
            ),
            ("/dashboard/api/mentions", "GET", Session),
            ("/dashboard/api/session-questions", "GET", Session),
            (
                "/dashboard/api/session-questions/{ask_id}/answer",
                "POST",
                Session,
            ),
            ("/dashboard/api/shutdown", "POST", Loopback),
            ("/ask", "POST", Loopback),
            ("/steps", "POST", Loopback),
            ("/board/prompt", "POST", Loopback),
            ("/board/context", "POST", Loopback),
            ("/board/post", "POST", Loopback),
            ("/host-jobs/open", "POST", Loopback),
            ("/host-jobs/close", "POST", Loopback),
            ("/session-ask", "POST", Loopback),
            ("/session-ask/close", "POST", Loopback),
            ("/session-ask/channel", "POST", Loopback),
            ("/session-ask/{ask_id}/wait", "POST", Loopback),
        ]
    };

    #[test]
    fn the_route_table_lists_every_registered_route() {
        let sources = [
            include_str!("actions.rs"),
            include_str!("ask.rs"),
            include_str!("auth.rs"),
            include_str!("board_worker.rs"),
            include_str!("boards.rs"),
            include_str!("events.rs"),
            include_str!("insights.rs"),
            include_str!("memory.rs"),
            include_str!("routes.rs"),
            include_str!("host_jobs.rs"),
            include_str!("session_ask.rs"),
            include_str!("steps.rs"),
        ];
        let mut registered = 0;
        for source in sources {
            let code = source.split("mod tests {").next().unwrap();
            for call in code.split(".route(").skip(1) {
                let Some(pattern) = call.trim_start().strip_prefix('"') else {
                    continue;
                };
                let pattern = pattern.split('"').next().unwrap();
                registered += 1;
                assert!(
                    ROUTES.iter().any(|(listed, _, _)| *listed == pattern),
                    "{pattern} is not in ROUTES"
                );
            }
        }
        assert_eq!(registered, ROUTES.len());
    }

    /// A request path of the pattern `pattern`.
    fn concrete(pattern: &str) -> String {
        pattern
            .split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The router with no runtime, so that a request that passes the access rule changes nothing.
    async fn access_daemon(remote: bool, client: Option<IpAddr>) -> (DashboardState, SocketAddr) {
        let state = DashboardState::new(DashboardOptions {
            remote_access: remote,
            login_token: LOGIN_TOKEN.to_owned(),
            ..DashboardOptions::default()
        });
        let address = serve_as(dashboard_router(state.clone()), client).await;
        (state, address)
    }

    /// One same-origin request to `host`, with a session cookie when `session` is set.
    async fn call(
        address: SocketAddr,
        method: &str,
        pattern: &str,
        host: &str,
        session: Option<&str>,
    ) -> Reply {
        let origin = format!("http://{host}");
        let cookie = session.map(|id| format!("refract_session={id}"));
        let mut headers = vec![("Host", host)];
        if method == "POST" {
            headers.extend([
                ("Origin", origin.as_str()),
                ("X-Refract-Dashboard", "1"),
                ("Content-Type", "application/json"),
            ]);
        }
        if let Some(cookie) = cookie.as_deref() {
            headers.push(("Cookie", cookie));
        }
        let body: &[u8] = if method == "POST" { b"{}" } else { b"" };
        request(address, method, &concrete(pattern), &headers, body).await
    }

    fn passed_the_access_rule(reply: &Reply) -> bool {
        !matches!(reply.status, 401 | 403) || reply.body.contains("invalid_token")
    }

    fn assert_forbidden(reply: &Reply, pattern: &str) {
        assert_eq!(reply.status, 403, "{pattern}: {}", reply.body);
        assert_eq!(json_of(reply)["code"], "forbidden", "{pattern}");
    }

    #[tokio::test]
    async fn without_remote_access_a_remote_client_gets_403_on_every_route() {
        let (state, address) = access_daemon(false, Some(IpAddr::from([203, 0, 113, 5]))).await;
        let session = state.sessions.create();
        for &(pattern, method, _) in ROUTES {
            for session in [None, Some(session.as_str())] {
                let reply = call(address, method, pattern, REMOTE_HOST, session).await;
                assert_forbidden(&reply, pattern);
            }
        }
    }

    #[tokio::test]
    async fn in_remote_mode_a_client_without_a_session_reaches_only_the_public_routes() {
        let (_state, address) = access_daemon(true, Some(IpAddr::from([203, 0, 113, 5]))).await;
        for &(pattern, method, access) in ROUTES {
            let reply = call(address, method, pattern, REMOTE_HOST, None).await;
            match access {
                Access::Public => {
                    assert!(passed_the_access_rule(&reply), "{pattern}: {}", reply.body);
                }
                Access::Session => {
                    assert_eq!(reply.status, 401, "{pattern}: {}", reply.body);
                    assert_eq!(json_of(&reply)["code"], "login_required", "{pattern}");
                }
                Access::Loopback => assert_forbidden(&reply, pattern),
            }
        }
    }

    #[tokio::test]
    async fn in_remote_mode_a_session_never_opens_a_worker_hook_or_daemon_route() {
        let (state, address) = access_daemon(true, Some(IpAddr::from([203, 0, 113, 5]))).await;
        let mut session = state.sessions.create();
        for &(pattern, method, access) in ROUTES {
            // The logout route ends the session that it receives.
            if !state.sessions.valid(Some(&session)) {
                session = state.sessions.create();
            }
            let reply = call(address, method, pattern, REMOTE_HOST, Some(&session)).await;
            if access == Access::Loopback {
                assert_forbidden(&reply, pattern);
            } else {
                assert!(passed_the_access_rule(&reply), "{pattern}: {}", reply.body);
            }
        }
    }

    #[tokio::test]
    async fn a_loopback_client_with_a_foreign_host_gets_403_on_every_route() {
        for remote in [false, true] {
            let (state, address) = access_daemon(remote, None).await;
            let session = state.sessions.create();
            for &(pattern, method, _) in ROUTES {
                let host = "evil.example:8765";
                let reply = call(address, method, pattern, host, Some(&session)).await;
                assert_forbidden(&reply, pattern);
            }
        }
    }

    #[tokio::test]
    async fn a_loopback_client_needs_no_session_on_a_gated_route() {
        for remote in [false, true] {
            let (_state, address) = access_daemon(remote, None).await;
            let host = address.to_string();
            for &(pattern, method, access) in ROUTES {
                if access != Access::Session {
                    continue;
                }
                let reply = call(address, method, pattern, &host, None).await;
                assert!(
                    !matches!(reply.status, 401 | 403),
                    "{pattern}: {}",
                    reply.body
                );
            }
        }
    }

    // ---- quotas, updates, and repositories -----------------------------------------------------------------------

    /// A monitor that records each read.
    #[derive(Default)]
    struct RecordingQuotas {
        reads: Mutex<Vec<(String, bool)>>,
    }

    impl QuotaMonitor for RecordingQuotas {
        fn probing_enabled(&self) -> bool {
            true
        }

        fn read(&self, provider: &str, force: bool) -> Value {
            self.reads
                .lock()
                .unwrap()
                .push((provider.to_owned(), force));
            json!({"id": provider})
        }

        fn ttl_s(&self) -> f64 {
            300.0
        }
    }

    #[tokio::test]
    async fn the_quota_route_forces_a_probe_only_for_refresh_1() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let monitor = Arc::new(RecordingQuotas::default());
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            quotas: Some(monitor.clone()),
            ..DashboardOptions::default()
        });
        let address = serve_as(dashboard_router(state), None).await;
        for (query, force) in [
            ("", false),
            ("?refresh=1", true),
            ("?refresh=0", false),
            ("?refresh=true", false),
            ("?refresh=2", false),
            ("?refresh=", false),
        ] {
            let reply = get(address, &format!("/dashboard/api/quotas{query}")).await;
            assert_eq!(reply.status, 200, "{query}");
            let mut reads = std::mem::take(&mut *monitor.reads.lock().unwrap());
            reads.sort();
            let expected = ["antigravity", "claude", "codex"].map(|id| (id.to_owned(), force));
            assert_eq!(reads, expected, "{query}");
        }
    }

    /// The release cache of the daemon, with the opt-out as a field so that no test changes the environment.
    struct CachedUpdates {
        disabled: bool,
    }

    impl UpdateSource for CachedUpdates {
        fn update_check_disabled(&self) -> bool {
            self.disabled
        }
        fn run_check(&self, _home: &Path) {}
        fn read_update_status(&self, home: &Path) -> Option<String> {
            ReleaseUpdates.read_update_status(home)
        }
        fn claim_update_notification(&self, _home: &Path, _version: &str) -> bool {
            false
        }
        fn send_update_notification(&self, _version: &str) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn the_update_route_reports_a_newer_cached_version_unless_checks_are_off() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let home = harness.runtime.config.home.clone();
        std::fs::create_dir_all(&home).unwrap();
        let mut addresses = Vec::new();
        for disabled in [false, true] {
            let state = DashboardState::new(DashboardOptions {
                runtime: Some(harness.runtime.clone()),
                updates: Some(Arc::new(CachedUpdates { disabled })),
                ..DashboardOptions::default()
            });
            addresses.push(serve_as(dashboard_router(state), None).await);
        }
        let (enabled, disabled) = (addresses[0], addresses[1]);
        let none = json!({"update_available": false, "latest_version": null});
        let newer = json!({"update_available": true, "latest_version": "99999.0.0"});
        for (cached, expected) in [
            (None, &none),
            (Some(crate::VERSION), &none),
            (Some("99999.0.0; rm -rf /"), &none),
            (Some("99999.0.0"), &newer),
        ] {
            if let Some(version) = cached {
                let cache = json!({
                    "schema": 1, "checked_at": 1e12, "latest_version": version, "update_available": true,
                });
                std::fs::write(home.join("update-check.json"), cache.to_string()).unwrap();
            }
            let reply = get(enabled, "/dashboard/api/update").await;
            assert_eq!(reply.status, 200, "{cached:?}");
            assert_eq!(reply.header("cache-control"), Some("no-store"));
            assert_eq!(&json_of(&reply), expected, "{cached:?}");
        }
        let reply = get(disabled, "/dashboard/api/update").await;
        assert_eq!(json_of(&reply), none);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
    }

    async fn job_in(harness: &Harness, project_id: &str, job_id: &str) {
        let job = NewJob {
            job_id: job_id.to_owned(),
            project_id: project_id.to_owned(),
            agent: "advise".to_owned(),
            profile: "base".to_owned(),
            prompt: "p".to_owned(),
            plan_json: "{}".to_owned(),
            session: "s".to_owned(),
            ..NewJob::default()
        };
        harness.runtime.database.create_job(job).await.unwrap();
    }

    fn repo_info(repo_root: &str, branch: &str, removed: bool) -> RepoInfo {
        RepoInfo {
            repo_root: repo_root.to_owned(),
            branch: branch.to_owned(),
            removed,
        }
    }

    fn signals(state: &DashboardState) -> usize {
        state.refresh_signals.load(Ordering::SeqCst)
    }

    fn job_ids(body: &Value) -> Vec<String> {
        let mut ids: Vec<String> = body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|job| job["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn the_jobs_route_signals_a_refresh_for_an_unmapped_root_and_never_maps_it_itself() {
        let (harness, state, address) = fixture().await;
        let root = harness.project.root.clone();
        job_in(&harness, &harness.project.id, "j1").await;

        let reply = get(address, "/dashboard/api/jobs").await;
        assert_eq!(reply.status, 200);
        assert_eq!(job_ids(&json_of(&reply)), ["j1"]);
        assert_eq!(signals(&state), 1);
        assert!(
            state.repos.lookup(&root).is_none(),
            "the request mapped the root"
        );

        state
            .repos
            .set_entries([(root.clone(), repo_info(&root, "main", false))]);
        assert_eq!(get(address, "/dashboard/api/jobs").await.status, 200);
        assert_eq!(signals(&state), 1);
    }

    #[tokio::test]
    async fn the_detail_route_names_the_main_repository_of_a_worktree_job() {
        let (harness, state, address) = fixture().await;
        let root = harness.project.root.clone();
        job_in(&harness, &harness.project.id, "j1").await;

        let body = json_of(&get(address, "/dashboard/api/jobs/j1").await);
        assert_eq!(body.get("repo_root"), Some(&Value::Null));
        assert_eq!(signals(&state), 1);

        state
            .repos
            .set_entries([(root, repo_info("C:/Repos/App", "feat/ui", false))]);
        let body = json_of(&get(address, "/dashboard/api/jobs/j1").await);
        assert_eq!(body["repo_root"], "C:/Repos/App");
        assert_eq!(body["branch"], "feat/ui");
        assert_eq!(body["removed"], false);
        assert_eq!(signals(&state), 1);
    }

    #[tokio::test]
    async fn the_jobs_route_hides_removed_worktrees_until_show_removed() {
        let (harness, state, address) = fixture().await;
        let (main, gone, dead) = (
            r"C:\Repos\App",
            r"C:\Repos\App\.claude\worktrees\gone",
            r"C:\Repos\Dead",
        );
        let roots = [main, gone, dead, "/missing/orphan", "/cache/miss"];
        let mut ids = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            let project = harness
                .runtime
                .database
                .upsert_project(&format!("p-{index}"), root)
                .await
                .unwrap();
            job_in(&harness, &project.id, &format!("j-{index}")).await;
            ids.push(project.id);
        }
        // The harness project has no job, so the options do not list it.
        state.repos.set_entries([
            (main.to_owned(), repo_info("C:/Repos/App", "main", false)),
            (gone.to_owned(), repo_info("C:/Repos/App", "gone", true)),
            (dead.to_owned(), repo_info("C:/Repos/Dead", "old", true)),
            (
                "/missing/orphan".to_owned(),
                repo_info(REMOVED_WORKTREES_GROUP, "", true),
            ),
        ]);

        let body = json_of(&get(address, "/dashboard/api/jobs").await);
        assert_eq!(job_ids(&body), ["j-0", "j-4"]);
        assert_eq!(signals(&state), 1);
        let worktree = |id: &str, root: &str, branch: &str| json!({"project_id": id, "root": root, "branch": branch, "removed": false});
        assert_eq!(
            body["options"]["repos"],
            json!([
                {"root": "/cache/miss", "worktrees": [worktree(&ids[4], "/cache/miss", "")]},
                {"root": "C:/Repos/App", "worktrees": [worktree(&ids[0], main, "main")]},
            ])
        );

        let shown = json_of(&get(address, "/dashboard/api/jobs?show_removed=1").await);
        assert_eq!(job_ids(&shown), ["j-0", "j-1", "j-2", "j-3", "j-4"]);
        let groups = shown["options"]["repos"].as_array().unwrap();
        let group_roots: Vec<&str> = groups
            .iter()
            .map(|group| group["root"].as_str().unwrap())
            .collect();
        assert_eq!(
            group_roots,
            [
                "/cache/miss",
                "C:/Repos/App",
                "C:/Repos/Dead",
                REMOVED_WORKTREES_GROUP
            ]
        );
        assert_eq!(groups[1]["worktrees"].as_array().unwrap().len(), 2);
    }
}
