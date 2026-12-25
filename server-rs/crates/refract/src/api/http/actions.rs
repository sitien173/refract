//! Port of `server/src/refract/api/http/actions.py`: the state-changing dashboard routes: cancel, dismiss, submit from a job, answer,
//! progress close, workspace prune, and the shutdown of the stop command.

use axum::Router;
use axum::response::Response;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use crate::api::http::common::{
    DashboardState, MAX_CSRF_DRAIN_BYTES, RUNTIME_INACTIVE, Req, api_error, api_error_recovery,
    api_error_unchanged, api_json_response, check_csrf, constant_time_eq, handler, loopback_route,
    map_orchestration_error, parse_json_body, store_failure,
};
use crate::runtime::Runtime;

const DAEMON_NOT_STOPPED: &str = "The daemon was not stopped.";
const FROM_JOB_CONFLICTS: [&str; 4] = ["prompt", "agent", "profile", "session"];
const FROM_JOB_FIELDS: [&str; 3] = ["from_job", "target", "fresh"];

/// The CSRF check, the body, and the runtime that every browser action needs.
async fn post_preamble(
    state: &DashboardState,
    request: &mut Req,
) -> Result<(Arc<Runtime>, Map<String, Value>), Response> {
    if let Some(rejection) = check_csrf(state, request) {
        request.drain_body(MAX_CSRF_DRAIN_BYTES).await;
        return Err(rejection);
    }
    let body = parse_json_body(request, "No job was changed.").await?;
    match state.runtime.clone() {
        Some(runtime) => Ok((runtime, body)),
        None => Err(api_error(RUNTIME_INACTIVE, 503, "runtime_unavailable")),
    }
}

/// The names in `body` that are not in `allowed`, sorted.
fn unknown_fields(body: &Map<String, Value>, allowed: &[&str]) -> Vec<String> {
    let mut unknown: Vec<String> = body
        .keys()
        .filter(|name| !allowed.contains(&name.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    unknown
}

fn unsupported(unknown: &[String]) -> Response {
    api_error(
        &format!("Unsupported field: {}.", unknown.join(", ")),
        400,
        "invalid_request",
    )
}

async fn cancel(state: DashboardState, mut request: Req) -> Response {
    let (runtime, _) = match post_preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    match runtime.cancel(request.param("job_id")).await {
        Ok(result) => api_json_response(&json!({
            "job_id": result.job_id,
            "state": result.state,
            "success": result.success,
        })),
        Err(error) => map_orchestration_error(&error),
    }
}

async fn dismiss(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match post_preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let unknown = unknown_fields(&body, &["dismissed"]);
    if !unknown.is_empty() {
        return unsupported(&unknown);
    }
    let Some(Value::Bool(dismissed)) = body.get("dismissed") else {
        return api_error("dismissed must be a boolean", 400, "invalid_request");
    };
    let job_id = request.param("job_id");
    match runtime.database.set_job_dismissed(job_id, *dismissed).await {
        Ok("unknown_job") => api_error("Job not found", 404, "unknown_job"),
        Ok("invalid_state") => api_error(
            "Only failed, cancelled, or interrupted jobs can be dismissed.",
            409,
            "invalid_state",
        ),
        Ok(_) => api_json_response(&json!({"job_id": job_id, "dismissed": dismissed})),
        Err(error) => store_failure(&error),
    }
}

fn non_empty_text(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

async fn close_progress(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match post_preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let unknown = unknown_fields(&body, &["repo_root", "updated_at"]);
    if !unknown.is_empty() {
        return unsupported(&unknown);
    }
    let Some(repo_root) = non_empty_text(body.get("repo_root")) else {
        return api_error(
            "repo_root must be a non-empty string",
            400,
            "invalid_request",
        );
    };
    let Some(updated_at) = non_empty_text(body.get("updated_at")) else {
        return api_error(
            "updated_at must be a non-empty string",
            400,
            "invalid_request",
        );
    };
    api_json_response(&json!({"closed": runtime.close_progress(repo_root, updated_at)}))
}

/// Queue a copy of a terminal job through the `submit(from_job=...)` path that the MCP tool uses.
pub(crate) async fn submit_from_job(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match post_preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    if body.contains_key("workflow") {
        return api_error_recovery(
            "The retry action no longer accepts workflow.",
            400,
            "invalid_request",
            "No job was changed.",
            "Pass agent instead of workflow.",
        );
    }
    // Same rule as the MCP `submit` tool: an empty string counts as unset.
    let given: Vec<&str> = FROM_JOB_CONFLICTS
        .iter()
        .copied()
        .filter(|name| {
            body.get(*name)
                .is_some_and(|value| value != &Value::String(String::new()))
        })
        .collect();
    if !given.is_empty() {
        return api_error_recovery(
            &format!("from_job cannot be combined with {}.", given.join(", ")),
            400,
            "invalid_request",
            "No job was changed.",
            "Pass either from_job, with optional target and fresh, or agent and prompt.",
        );
    }
    let allowed: Vec<&str> = FROM_JOB_FIELDS
        .iter()
        .chain(FROM_JOB_CONFLICTS.iter())
        .copied()
        .collect();
    let unknown = unknown_fields(&body, &allowed);
    if !unknown.is_empty() {
        return api_error_recovery(
            &format!("Unsupported field: {}.", unknown.join(", ")),
            400,
            "invalid_request",
            "No job was changed.",
            "Pass only from_job, target and fresh.",
        );
    }
    let Some(Value::String(from_job)) = body
        .get("from_job")
        .filter(|value| *value != &Value::String(String::new()))
    else {
        return api_error(
            "from_job must be a non-empty string",
            400,
            "invalid_request",
        );
    };
    let target = match body.get("target") {
        None => "",
        Some(Value::String(target)) => target.as_str(),
        Some(_) => return api_error("target must be a string", 400, "invalid_request"),
    };
    let fresh = match body.get("fresh") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(fresh)) => Some(*fresh),
        Some(_) => return api_error("fresh must be a boolean", 400, "invalid_request"),
    };
    match runtime
        .submit_from_job(from_job, "", target, fresh, None)
        .await
    {
        Ok(result) => api_json_response(&json!({
            "job_id": result.job_id,
            "state": result.state,
            "from_job": from_job,
        })),
        Err(error) => map_orchestration_error(&error),
    }
}

async fn answer(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match post_preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let Some(Value::String(question_id)) = body
        .get("question_id")
        .filter(|value| *value != &Value::String(String::new()))
    else {
        return api_error(
            "question_id must be a non-empty string",
            400,
            "invalid_request",
        );
    };
    let Some(Value::String(answer)) = body
        .get("answer")
        .filter(|value| *value != &Value::String(String::new()))
    else {
        return api_error("answer must be a non-empty string", 400, "invalid_request");
    };
    match runtime
        .job_answer(request.param("job_id"), answer, Some(question_id), "user")
        .await
    {
        Ok(result) => api_json_response(&json!({
            "job_id": result.job_id,
            "state": result.state,
            "success": result.success,
        })),
        Err(error) => map_orchestration_error(&error),
    }
}

/// True when the request carries the daemon token of `daemon.json` as a bearer token.
fn has_daemon_token(state: &DashboardState, request: &Req) -> bool {
    let header = request.header("authorization").unwrap_or_default();
    let (scheme, supplied) = header.split_once(' ').unwrap_or((header.as_str(), ""));
    let expected = state.shutdown_token();
    !expected.is_empty()
        && scheme.eq_ignore_ascii_case("bearer")
        && constant_time_eq(supplied.as_bytes(), expected.as_bytes())
}

fn unauthorized(unchanged: &str) -> Response {
    api_error_recovery(
        "Unauthorized",
        401,
        "unauthorized",
        unchanged,
        "Read the token from daemon.json in the Refract home directory.",
    )
}

/// List the workspaces that `refract workspace prune` selects, and remove them when the body says `remove`.
///
/// Bearer token only, as for the stop command. The body is `{"older_than_days": N, "remove": bool}`.
async fn prune_workspaces(state: DashboardState, mut request: Req) -> Response {
    let unchanged = "No workspace was removed.";
    if !has_daemon_token(&state, &request) {
        return unauthorized(unchanged);
    }
    let body = match parse_json_body(&mut request, unchanged).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys != ["older_than_days", "remove"] {
        return api_error_unchanged(
            "The body must hold exactly older_than_days and remove.",
            400,
            "invalid_request",
            unchanged,
        );
    }
    let days = match body.get("older_than_days") {
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            number.as_i64().filter(|days| *days >= 0)
        }
        _ => None,
    };
    let Some(days) = days else {
        return api_error_unchanged(
            "older_than_days must be an integer of 0 or more",
            400,
            "invalid_request",
            unchanged,
        );
    };
    let Some(Value::Bool(remove)) = body.get("remove") else {
        return api_error_unchanged(
            "remove must be a boolean",
            400,
            "invalid_request",
            unchanged,
        );
    };
    let Some(runtime) = state.runtime.clone() else {
        return api_error_unchanged(RUNTIME_INACTIVE, 503, "runtime_unavailable", unchanged);
    };
    match runtime.workspaces.prune(days, *remove, None).await {
        Ok(entries) => api_json_response(&json!({"workspaces": entries})),
        Err(error) => store_failure(&error),
    }
}

/// Latch the daemon shut for the stop command. Bearer token only, with no browser CSRF flow.
///
/// The optional body `{"force": true}` stops the daemon even when jobs are queued or running.
async fn shutdown(state: DashboardState, mut request: Req) -> Response {
    if !has_daemon_token(&state, &request) {
        return unauthorized(DAEMON_NOT_STOPPED);
    }
    let body = match parse_json_body(&mut request, DAEMON_NOT_STOPPED).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let force = match body.get("force") {
        None => false,
        Some(Value::Bool(force)) => *force,
        Some(_) => {
            return api_error_unchanged(
                "force must be a boolean",
                400,
                "invalid_request",
                DAEMON_NOT_STOPPED,
            );
        }
    };
    let Some(runtime) = state.runtime.clone() else {
        return api_error_unchanged(
            RUNTIME_INACTIVE,
            503,
            "runtime_unavailable",
            DAEMON_NOT_STOPPED,
        );
    };
    let Some(request_exit) = state.request_exit() else {
        return api_error_unchanged(
            "Daemon cannot exit on request",
            503,
            "shutdown_unavailable",
            DAEMON_NOT_STOPPED,
        );
    };
    match runtime.shutdown_if_idle(force).await {
        Ok(report) => {
            if report.stopping {
                request_exit();
            }
            api_json_response(&json!({
                "stopping": report.stopping,
                "running": report.running,
                "queued": report.queued,
            }))
        }
        Err(error) => map_orchestration_error(&error),
    }
}

/// The action routes. `POST /dashboard/api/jobs` is part of the read route of the same path, in `routes`.
pub fn action_routes(state: &DashboardState) -> Router {
    use crate::api::http::common::dashboard_route;
    Router::new()
        .route(
            "/dashboard/api/jobs/{job_id}/cancel",
            dashboard_route(state, true, vec![("POST", handler(cancel))]),
        )
        .route(
            "/dashboard/api/jobs/{job_id}/dismiss",
            dashboard_route(state, true, vec![("POST", handler(dismiss))]),
        )
        .route(
            "/dashboard/api/jobs/{job_id}/answer",
            dashboard_route(state, true, vec![("POST", handler(answer))]),
        )
        .route(
            "/dashboard/api/progress/close",
            dashboard_route(state, true, vec![("POST", handler(close_progress))]),
        )
        .route(
            "/dashboard/api/shutdown",
            loopback_route(state, vec![("POST", handler(shutdown))]),
        )
        .route(
            "/dashboard/api/workspaces/prune",
            loopback_route(state, vec![("POST", handler(prune_workspaces))]),
        )
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::api::http::common::DashboardOptions;
    use crate::api::http::common::test_util::serve_as;
    use crate::api::http::routes::dashboard_router;
    use crate::api::mcp::app::test_http::{Reply, request};
    use crate::runtime::test_support::{ClosureDrivers, Harness};

    const TOKEN: &str = "daemon-secret";

    struct Fixture {
        harness: Harness,
        address: SocketAddr,
        exits: Arc<AtomicUsize>,
    }

    async fn fixture_with(client: Option<IpAddr>) -> Fixture {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let exits = Arc::new(AtomicUsize::new(0));
        let counter = exits.clone();
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            shutdown_token: TOKEN.to_owned(),
            request_exit: Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
            ..DashboardOptions::default()
        });
        let address = serve_as(dashboard_router(state), client).await;
        Fixture {
            harness,
            address,
            exits,
        }
    }

    async fn fixture() -> Fixture {
        fixture_with(None).await
    }

    impl Fixture {
        /// A browser POST with the CSRF headers of the dashboard.
        async fn post(&self, path: &str, body: &Value) -> Reply {
            let origin = format!("http://{}", self.address);
            let headers = [
                ("Origin", origin.as_str()),
                ("X-Refract-Dashboard", "1"),
                ("Content-Type", "application/json"),
            ];
            request(
                self.address,
                "POST",
                path,
                &headers,
                body.to_string().as_bytes(),
            )
            .await
        }

        /// A command line POST with the bearer token.
        async fn bearer(&self, path: &str, token: Option<&str>, body: &str) -> Reply {
            let value = token.map(|token| format!("Bearer {token}"));
            let mut headers = vec![("Content-Type", "application/json")];
            if let Some(value) = value.as_deref() {
                headers.push(("Authorization", value));
            }
            request(self.address, "POST", path, &headers, body.as_bytes()).await
        }
    }

    fn json_of(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("not JSON: {}", reply.body))
    }

    fn assert_error(reply: &Reply, status: u16, code: &str, message: &str) {
        assert_eq!(reply.status, status, "{}", reply.body);
        let body = json_of(reply);
        assert_eq!(body["code"], code, "{}", reply.body);
        assert_eq!(body["error"], message, "{}", reply.body);
    }

    #[tokio::test]
    async fn every_browser_action_rejects_a_missing_origin_and_drains_a_large_body() {
        let fixture = fixture().await;
        let big = "x".repeat(300_000);
        for path in [
            "/dashboard/api/jobs/j/cancel",
            "/dashboard/api/jobs/j/dismiss",
            "/dashboard/api/jobs/j/answer",
            "/dashboard/api/jobs",
            "/dashboard/api/progress/close",
        ] {
            let reply = request(
                fixture.address,
                "POST",
                path,
                &[("Content-Type", "application/json")],
                big.as_bytes(),
            )
            .await;
            assert_eq!(reply.status, 403, "{path}");
            assert_eq!(json_of(&reply)["code"], "csrf_rejected", "{path}");
        }
    }

    #[tokio::test]
    async fn dismiss_validates_its_body_and_the_job_state() {
        let fixture = fixture().await;
        let job_id = fixture.harness.submit("work").await;
        let path = format!("/dashboard/api/jobs/{job_id}/dismiss");
        assert_error(
            &fixture
                .post(&path, &json!({"dismissed": true, "extra": 1, "also": 2}))
                .await,
            400,
            "invalid_request",
            "Unsupported field: also, extra.",
        );
        for body in [
            json!({}),
            json!({"dismissed": "yes"}),
            json!({"dismissed": 1}),
            json!({"dismissed": null}),
        ] {
            assert_error(
                &fixture.post(&path, &body).await,
                400,
                "invalid_request",
                "dismissed must be a boolean",
            );
        }
        assert_error(
            &fixture
                .post(
                    "/dashboard/api/jobs/nope/dismiss",
                    &json!({"dismissed": true}),
                )
                .await,
            404,
            "unknown_job",
            "Job not found",
        );
        assert_error(
            &fixture.post(&path, &json!({"dismissed": true})).await,
            409,
            "invalid_state",
            "Only failed, cancelled, or interrupted jobs can be dismissed.",
        );
        fixture.harness.fail(&job_id).await;
        let reply = fixture.post(&path, &json!({"dismissed": true})).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(
            json_of(&reply),
            json!({"job_id": job_id, "dismissed": true})
        );
        let reply = fixture.post(&path, &json!({"dismissed": false})).await;
        assert_eq!(
            json_of(&reply),
            json!({"job_id": job_id, "dismissed": false})
        );
    }

    #[tokio::test]
    async fn cancel_stops_a_queued_job_and_reports_an_unknown_one() {
        let fixture = fixture().await;
        assert_error(
            &fixture
                .post("/dashboard/api/jobs/nope/cancel", &json!({}))
                .await,
            404,
            "unknown_job",
            "Job does not exist.",
        );
        let job_id = fixture.harness.submit("work").await;
        let reply = fixture
            .post(&format!("/dashboard/api/jobs/{job_id}/cancel"), &json!({}))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["job_id"], job_id);
        assert_eq!(body["success"], true);
        assert_eq!(body["state"], "cancelled");
    }

    #[tokio::test]
    async fn submit_from_job_checks_each_field() {
        let fixture = fixture().await;
        let jobs = "/dashboard/api/jobs";
        let reply = fixture
            .post(jobs, &json!({"from_job": "x", "workflow": "w"}))
            .await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "The retry action no longer accepts workflow.",
        );
        assert_eq!(
            json_of(&reply)["recovery"],
            "Pass agent instead of workflow."
        );
        let reply = fixture
            .post(jobs, &json!({"from_job": "x", "prompt": "p", "agent": "a"}))
            .await;
        assert_error(
            &reply,
            400,
            "invalid_request",
            "from_job cannot be combined with prompt, agent.",
        );
        assert_error(
            &fixture
                .post(jobs, &json!({"from_job": "x", "foo": 1}))
                .await,
            400,
            "invalid_request",
            "Unsupported field: foo.",
        );
        for body in [json!({}), json!({"from_job": ""}), json!({"from_job": 5})] {
            assert_error(
                &fixture.post(jobs, &body).await,
                400,
                "invalid_request",
                "from_job must be a non-empty string",
            );
        }
        assert_error(
            &fixture
                .post(jobs, &json!({"from_job": "x", "target": 5}))
                .await,
            400,
            "invalid_request",
            "target must be a string",
        );
        assert_error(
            &fixture
                .post(jobs, &json!({"from_job": "x", "fresh": "yes"}))
                .await,
            400,
            "invalid_request",
            "fresh must be a boolean",
        );
        // An empty string counts as unset.
        let reply = fixture
            .post(
                jobs,
                &json!({"from_job": "nope", "prompt": "", "agent": ""}),
            )
            .await;
        assert_error(
            &reply,
            404,
            "unknown_job",
            json_of(&reply)["error"].as_str().unwrap(),
        );
    }

    #[tokio::test]
    async fn submit_from_job_queues_a_copy_of_a_failed_job() {
        let fixture = fixture().await;
        let job_id = fixture.harness.submit("work").await;
        fixture.harness.fail(&job_id).await;
        let reply = fixture
            .post(
                "/dashboard/api/jobs",
                &json!({"from_job": job_id, "target": "primary"}),
            )
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["from_job"], job_id);
        assert_ne!(body["job_id"], job_id);
        assert_eq!(body["state"], "queued");
    }

    #[tokio::test]
    async fn answer_validates_its_fields() {
        let fixture = fixture().await;
        let path = "/dashboard/api/jobs/j/answer";
        for body in [
            json!({"answer": "a"}),
            json!({"question_id": "", "answer": "a"}),
            json!({"question_id": 3, "answer": "a"}),
        ] {
            assert_error(
                &fixture.post(path, &body).await,
                400,
                "invalid_request",
                "question_id must be a non-empty string",
            );
        }
        for body in [
            json!({"question_id": "1"}),
            json!({"question_id": "1", "answer": ""}),
        ] {
            assert_error(
                &fixture.post(path, &body).await,
                400,
                "invalid_request",
                "answer must be a non-empty string",
            );
        }
        let reply = fixture
            .post(
                "/dashboard/api/jobs/nope/answer",
                &json!({"question_id": "1", "answer": "a"}),
            )
            .await;
        assert_eq!(reply.status, 404, "{}", reply.body);
        assert_eq!(json_of(&reply)["code"], "unknown_job");
    }

    #[tokio::test]
    async fn progress_close_validates_its_fields() {
        let fixture = fixture().await;
        let path = "/dashboard/api/progress/close";
        assert_error(
            &fixture
                .post(path, &json!({"repo_root": "r", "updated_at": "t", "x": 1}))
                .await,
            400,
            "invalid_request",
            "Unsupported field: x.",
        );
        assert_error(
            &fixture.post(path, &json!({"updated_at": "t"})).await,
            400,
            "invalid_request",
            "repo_root must be a non-empty string",
        );
        assert_error(
            &fixture
                .post(path, &json!({"repo_root": "  ", "updated_at": "t"}))
                .await,
            400,
            "invalid_request",
            "repo_root must be a non-empty string",
        );
        assert_error(
            &fixture.post(path, &json!({"repo_root": "r"})).await,
            400,
            "invalid_request",
            "updated_at must be a non-empty string",
        );
        let reply = fixture
            .post(path, &json!({"repo_root": "r", "updated_at": "t"}))
            .await;
        assert_eq!(reply.status, 200);
        assert_eq!(json_of(&reply), json!({"closed": false}));
    }

    #[tokio::test]
    async fn an_action_without_a_runtime_answers_503() {
        let state = DashboardState::default();
        let address = serve_as(dashboard_router(state), None).await;
        let origin = format!("http://{address}");
        let headers = [
            ("Origin", origin.as_str()),
            ("X-Refract-Dashboard", "1"),
            ("Content-Type", "application/json"),
        ];
        let reply = request(
            address,
            "POST",
            "/dashboard/api/jobs/j/cancel",
            &headers,
            b"{}",
        )
        .await;
        assert_error(
            &reply,
            503,
            "runtime_unavailable",
            "Refract runtime is not active",
        );
    }

    #[tokio::test]
    async fn shutdown_needs_the_daemon_token() {
        let fixture = fixture().await;
        let path = "/dashboard/api/shutdown";
        for token in [None, Some("wrong"), Some("")] {
            let reply = fixture.bearer(path, token, "{}").await;
            assert_error(&reply, 401, "unauthorized", "Unauthorized");
            assert_eq!(json_of(&reply)["unchanged"], "The daemon was not stopped.");
        }
        assert_eq!(fixture.exits.load(Ordering::SeqCst), 0);
        let remote = fixture_with(Some(IpAddr::from([192, 0, 2, 10]))).await;
        let reply = remote.bearer(path, Some(TOKEN), "{}").await;
        assert_eq!(reply.status, 403);
        assert_eq!(remote.exits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn shutdown_validates_force_and_needs_an_exit_hook() {
        let fixture = fixture().await;
        let path = "/dashboard/api/shutdown";
        assert_error(
            &fixture
                .bearer(path, Some(TOKEN), r#"{"force": "yes"}"#)
                .await,
            400,
            "invalid_request",
            "force must be a boolean",
        );
        assert_error(
            &fixture.bearer(path, Some(TOKEN), "[1]").await,
            400,
            "invalid_request",
            "JSON body must be an object",
        );
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            shutdown_token: TOKEN.to_owned(),
            ..DashboardOptions::default()
        });
        let bare = Fixture {
            address: serve_as(dashboard_router(state), None).await,
            harness,
            exits: Arc::default(),
        };
        assert_error(
            &bare.bearer(path, Some(TOKEN), "{}").await,
            503,
            "shutdown_unavailable",
            "Daemon cannot exit on request",
        );
    }

    #[tokio::test]
    async fn shutdown_stops_an_idle_daemon_and_refuses_a_busy_one_unless_forced() {
        let busy = fixture().await;
        busy.harness.submit("work").await;
        let path = "/dashboard/api/shutdown";
        let reply = busy.bearer(path, Some(TOKEN), "").await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let body = json_of(&reply);
        assert_eq!(body["stopping"], false);
        assert_eq!(body["queued"], 1);
        assert_eq!(busy.exits.load(Ordering::SeqCst), 0);
        let reply = busy.bearer(path, Some(TOKEN), r#"{"force": true}"#).await;
        assert_eq!(json_of(&reply)["stopping"], true);
        assert_eq!(busy.exits.load(Ordering::SeqCst), 1);

        let idle = fixture().await;
        let reply = idle.bearer(path, Some(TOKEN), "{}").await;
        assert_eq!(
            json_of(&reply),
            json!({"stopping": true, "running": 0, "queued": 0})
        );
        assert_eq!(idle.exits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn prune_needs_the_daemon_token_and_an_exact_body() {
        let fixture = fixture().await;
        let path = "/dashboard/api/workspaces/prune";
        let reply = fixture
            .bearer(path, None, r#"{"older_than_days": 1, "remove": false}"#)
            .await;
        assert_error(&reply, 401, "unauthorized", "Unauthorized");
        assert_eq!(json_of(&reply)["unchanged"], "No workspace was removed.");
        for body in [
            "{}",
            r#"{"older_than_days": 1}"#,
            r#"{"older_than_days": 1, "remove": false, "x": 1}"#,
        ] {
            let reply = fixture.bearer(path, Some(TOKEN), body).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "The body must hold exactly older_than_days and remove.",
            );
        }
        for days in ["-1", "1.5", r#""3""#, "true", "null"] {
            let body = format!(r#"{{"older_than_days": {days}, "remove": false}}"#);
            let reply = fixture.bearer(path, Some(TOKEN), &body).await;
            assert_error(
                &reply,
                400,
                "invalid_request",
                "older_than_days must be an integer of 0 or more",
            );
        }
        let reply = fixture
            .bearer(
                path,
                Some(TOKEN),
                r#"{"older_than_days": 1, "remove": "no"}"#,
            )
            .await;
        assert_error(&reply, 400, "invalid_request", "remove must be a boolean");
        let reply = fixture
            .bearer(
                path,
                Some(TOKEN),
                r#"{"older_than_days": 0, "remove": false}"#,
            )
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(json_of(&reply), json!({"workspaces": []}));
    }
}
