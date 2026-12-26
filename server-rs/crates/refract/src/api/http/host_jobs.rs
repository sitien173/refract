//! The routes that the plugin hooks call to open and close a host job. They need the daemon token and a loopback
//! client, also in remote mode. No route logs a prompt, a reply, a token, or a transcript path.

use axum::Router;
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::api::http::common::{
    DashboardState, Req, api_error_recovery, api_error_unchanged, api_json_response, api_runtime,
    handler, loopback_route, map_orchestration_error,
};
use crate::api::http::session_ask::{authorized, read_limited_object};
use crate::runner::submission::HostOpen;

const NO_CHANGE: &str = "No job was changed.";

fn invalid(message: &str) -> Response {
    api_error_unchanged(message, 400, "invalid_request", NO_CHANGE)
}

/// The token check, the runtime, and the body that both routes start with.
async fn preamble(
    state: &DashboardState,
    request: &mut Req,
) -> Result<(std::sync::Arc<crate::runtime::Runtime>, Map<String, Value>), Response> {
    if !authorized(state, request) {
        return Err(api_error_recovery(
            "Unauthorized",
            401,
            "unauthorized",
            NO_CHANGE,
            "Read ask_token from daemon.json in the Refract home directory.",
        ));
    }
    let runtime = api_runtime(state)?;
    let body = read_limited_object(request, NO_CHANGE).await?;
    Ok((runtime, body))
}

/// A string field. An absent field is empty.
fn string(body: &Map<String, Value>, key: &str) -> Result<String, Response> {
    match body.get(key) {
        None => Ok(String::new()),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(invalid(&format!("{key} must be a string"))),
    }
}

fn open_request(body: &Map<String, Value>) -> Result<HostOpen, Response> {
    let Some(phase) = body
        .get("phase")
        .and_then(Value::as_i64)
        .filter(|phase| *phase >= 1)
    else {
        return Err(invalid("phase must be a positive integer"));
    };
    Ok(HostOpen {
        path: string(body, "path")?,
        plan: string(body, "plan")?,
        phase,
        role: string(body, "role")?,
        agent: string(body, "agent")?,
        model: string(body, "model")?,
        prompt: string(body, "prompt")?,
        session_id: string(body, "session_id")?,
        transcript_path: string(body, "transcript_path")?,
    })
}

async fn open(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let open = match open_request(&body) {
        Ok(open) => open,
        Err(response) => return response,
    };
    match runtime.open_host_job(open).await {
        Ok(job) => api_json_response(&json!({"job_id": job.id})),
        Err(error) => map_orchestration_error(&error),
    }
}

async fn close(state: DashboardState, mut request: Req) -> Response {
    let (runtime, body) = match preamble(&state, &mut request).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let fields = ["job_id", "state", "result", "model"].map(|key| string(&body, key));
    let [job_id, job_state, result, model] = match fields {
        [Ok(job_id), Ok(job_state), Ok(result), Ok(model)] => [job_id, job_state, result, model],
        fields => {
            return fields
                .into_iter()
                .find_map(Result::err)
                .unwrap_or_else(|| invalid("Invalid body"));
        }
    };
    match runtime
        .close_host_job(&job_id, &job_state, &result, &model)
        .await
    {
        Ok(job) => api_json_response(&json!({"job_id": job.id, "state": job.state})),
        Err(error) => map_orchestration_error(&error),
    }
}

pub fn host_job_routes(state: &DashboardState) -> Router {
    let loopback = |function| loopback_route(state, vec![("POST", function)]);
    Router::new()
        .route("/host-jobs/open", loopback(handler(open)))
        .route("/host-jobs/close", loopback(handler(close)))
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use serde_json::{Value, json};

    use crate::api::http::test_fixture::{ASK_TOKEN, Fixture, json_of};
    use crate::api::mcp::app::test_http::Reply;
    use crate::runner::test_support::{capture_logs, events_named};
    use crate::runtime::RuntimeOptions;
    use crate::runtime::test_support::{FileTokens, eventually};
    use crate::store::board_views::BoardView;

    fn options() -> RuntimeOptions {
        RuntimeOptions {
            host_tokens: Some(Arc::new(FileTokens)),
            sweep_interval: Some(Duration::from_millis(50)),
            ..RuntimeOptions::default()
        }
    }

    async fn fixture_with(lease_s: u64, client: Option<IpAddr>) -> Fixture {
        let fixture = Fixture::start_tweaked(
            options(),
            move |config| config.host_job_lease_s = lease_s,
            client,
        )
        .await;
        fixture
            .harness
            .runtime
            .database
            .create_board(
                &fixture.harness.project.id,
                "wave",
                vec![
                    json!({"number": 1, "title": "One", "files": ["one"], "depends_on": []}),
                    json!({"number": 2, "title": "Two", "files": ["two"], "depends_on": []}),
                ],
            )
            .await
            .unwrap();
        fixture
    }

    async fn fixture() -> Fixture {
        fixture_with(3600, None).await
    }

    async fn board(fixture: &Fixture) -> BoardView {
        fixture
            .harness
            .runtime
            .database
            .board(&fixture.harness.project.id, "wave")
            .await
            .unwrap()
            .unwrap()
    }

    fn open_body(fixture: &Fixture, extra: Value) -> Value {
        let mut body = json!({
            "path": fixture.harness.project.root, "plan": "wave", "phase": 1, "role": "worker",
            "agent": "refract-worker-x", "model": "sonnet", "prompt": "Do it.", "session_id": "s-1",
            "transcript_path": "",
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    }

    async fn open(fixture: &Fixture, extra: Value) -> String {
        let reply = fixture
            .hook_post("/host-jobs/open", &open_body(fixture, extra))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        json_of(&reply)["job_id"].as_str().unwrap().to_owned()
    }

    async fn close(
        fixture: &Fixture,
        job_id: &str,
        state: &str,
        result: &str,
        model: &str,
    ) -> Reply {
        let body = json!({"job_id": job_id, "state": state, "result": result, "model": model});
        fixture.hook_post("/host-jobs/close", &body).await
    }

    fn token_of(fixture: &Fixture, job_id: &str) -> String {
        std::fs::read_to_string(fixture.harness.home.join("host-tokens").join(job_id)).unwrap()
    }

    async fn state_of(fixture: &Fixture, job_id: &str) -> String {
        fixture.harness.state(job_id).await.to_string()
    }

    async fn role_of(fixture: &Fixture, job_id: &str) -> Value {
        let database = &fixture.harness.runtime.database;
        database.job_record(job_id).await.unwrap().unwrap()["role"].clone()
    }

    #[tokio::test]
    async fn a_host_open_stores_the_role_and_writes_the_phase_row_with_a_new_revision() {
        let fixture = fixture().await;
        let before = board(&fixture).await.revision;

        let first = open(&fixture, json!({})).await;
        let second = open(&fixture, json!({})).await;
        let review = open(&fixture, json!({"role": "review", "agent": "reviewer.1"})).await;

        let after = board(&fixture).await;
        assert_eq!(after.phases[0].impl_job.as_deref(), Some(second.as_str()));
        assert_eq!(after.phases[0].review_job.as_deref(), Some(review.as_str()));
        assert_eq!(after.revision, before + 3);
        assert_eq!(role_of(&fixture, &first).await, "worker");
        assert_eq!(role_of(&fixture, &review).await, "review");
        assert_eq!(state_of(&fixture, &first).await, "running");
        let stale = fixture
            .harness
            .runtime
            .database
            .write_board_state(&after.id, before, None, Some(json!({})))
            .await;
        assert!(stale.is_err());
    }

    #[tokio::test]
    async fn a_host_open_for_a_worker_in_review_appends_to_fix_jobs() {
        let fixture = fixture().await;
        let implement = open(&fixture, json!({})).await;
        let row = board(&fixture).await;
        fixture
            .harness
            .runtime
            .database
            .update_phase(
                &row.id,
                row.revision,
                1,
                json!({"status": "reviewing"}).as_object().unwrap().clone(),
            )
            .await
            .unwrap();

        let fix = open(&fixture, json!({})).await;

        let after = board(&fixture).await;
        assert_eq!(
            after.phases[0].impl_job.as_deref(),
            Some(implement.as_str())
        );
        assert_eq!(after.state["fix_jobs"], json!([fix]));
    }

    #[tokio::test]
    async fn a_host_open_refuses_bad_input_and_leaves_no_job_and_no_board_change() {
        let fixture = fixture().await;
        let before = board(&fixture).await.revision;
        for extra in [
            json!({"role": "scout"}),
            json!({"agent": "a b"}),
            json!({"agent": "x".repeat(65)}),
            json!({"phase": 9}),
            json!({"phase": "1"}),
            json!({"plan": "none"}),
            json!({"prompt": " "}),
            json!({"model": 4}),
        ] {
            let reply = fixture
                .hook_post("/host-jobs/open", &open_body(&fixture, extra.clone()))
                .await;
            assert_eq!(reply.status, 400, "{extra}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request", "{extra}");
        }
        assert_eq!(board(&fixture).await.revision, before);
        open(&fixture, json!({"model": ""})).await;
    }

    #[tokio::test]
    async fn a_host_open_refuses_each_unsafe_transcript_path_with_one_message() {
        let fixture = fixture().await;
        let present = fixture.harness.dir.path().join("there.jsonl");
        std::fs::write(&present, "x").unwrap();
        let root = fixture.harness.dir.path().to_string_lossy().into_owned();
        let mut messages = std::collections::BTreeSet::new();
        for path in [
            "relative.jsonl".to_owned(),
            format!("{root}/a/../there.jsonl"),
            format!("{root}/there.txt"),
            "\\\\server\\share\\t.jsonl".to_owned(),
            "\\\\?\\C:\\t.jsonl".to_owned(),
            "\\\\.\\C:\\t.jsonl".to_owned(),
            "//server/share/t.jsonl".to_owned(),
            "\\/server/share/t.jsonl".to_owned(),
        ] {
            let body = open_body(&fixture, json!({"transcript_path": path}));
            let reply = fixture.hook_post("/host-jobs/open", &body).await;
            assert_eq!(reply.status, 400, "{path}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request", "{path}");
            assert!(!reply.body.contains("there."), "{}", reply.body);
            messages.insert(json_of(&reply)["error"].to_string());
        }
        assert_eq!(messages.len(), 1, "{messages:?}");
        let missing = fixture.harness.dir.path().join("missing.jsonl");
        open(&fixture, json!({"transcript_path": missing})).await;
        open(&fixture, json!({"transcript_path": present})).await;
    }

    #[tokio::test]
    async fn the_host_job_routes_need_the_daemon_token_and_a_loopback_client() {
        let (_guard, events) = capture_logs();
        let fixture = fixture().await;
        let session = fixture.harness.dir.path().join("private.jsonl");
        let job = open(&fixture, json!({"transcript_path": session})).await;
        let token = token_of(&fixture, &job);
        assert_eq!(events_named(&events, "host_job.opened").len(), 1);
        for event in events.lock().unwrap().iter() {
            let text = format!("{event:?}");
            assert!(
                !text.contains(token.trim()) && !text.contains("private.jsonl"),
                "{text}"
            );
        }
        let open_text = open_body(&fixture, json!({})).to_string();
        let close_text = json!({"job_id": job, "state": "succeeded", "result": ""}).to_string();
        let host = format!("Bearer {}", token.trim());
        for (path, body) in [
            ("/host-jobs/open", &open_text),
            ("/host-jobs/close", &close_text),
        ] {
            for header in [None, Some("Bearer wrong"), Some(host.as_str())] {
                let mut headers = vec![("Content-Type", "application/json")];
                headers.extend(header.map(|value| ("Authorization", value)));
                let reply = fixture.raw("POST", path, &headers, body.as_bytes()).await;
                assert_eq!(reply.status, 401, "{path} {header:?}: {}", reply.body);
                assert!(!reply.body.contains(token.trim()) && !reply.body.contains(ASK_TOKEN));
            }
        }
        assert_eq!(state_of(&fixture, &job).await, "running");

        let remote = fixture_with(3600, Some("203.0.113.9".parse().unwrap())).await;
        for path in ["/host-jobs/open", "/host-jobs/close"] {
            let reply = remote.hook_post(path, &json!({})).await;
            assert_eq!(reply.status, 403, "{path}: {}", reply.body);
        }
    }

    #[tokio::test]
    async fn a_host_close_replaces_the_alias_once_and_keeps_a_failed_reply() {
        let fixture = fixture().await;
        let database = &fixture.harness.runtime.database;
        let done = open(&fixture, json!({})).await;
        let token = token_of(&fixture, &done);

        let reply = close(&fixture, &done, "succeeded", "ERP", "claude-sonnet-x").await;

        assert_eq!(
            json_of(&reply),
            json!({"job_id": done, "state": "succeeded"})
        );
        assert!(!reply.body.contains(token.trim()));
        assert_eq!(
            database.job_attempts(&done).await.unwrap()[0]["model"],
            "claude-sonnet-x"
        );
        let record = database.job_record(&done).await.unwrap().unwrap();
        assert_eq!(record["model"], "claude-sonnet-x");
        let plan: Value = serde_json::from_str(record["plan_json"].as_str().unwrap()).unwrap();
        assert_eq!(plan["targets"][0]["model"], "claude-sonnet-x");

        let again = close(&fixture, &done, "failed", "late", "other").await;
        assert_eq!(again.status, 409, "{}", again.body);
        assert!(
            json_of(&again)["error"]
                .as_str()
                .unwrap()
                .contains("'succeeded'")
        );
        assert_eq!(
            database.job_attempts(&done).await.unwrap()[0]["model"],
            "claude-sonnet-x"
        );

        let failed = open(&fixture, json!({})).await;
        close(&fixture, &failed, "failed", "why it failed", "").await;
        let record = database.job_record(&failed).await.unwrap().unwrap();
        assert_eq!(
            (&record["result"], &record["model"]),
            (&json!("why it failed"), &json!("sonnet"))
        );
        let text = std::fs::read_to_string(database.result_path(&failed)).unwrap();
        assert_eq!(text, "why it failed");

        let other = open(&fixture, json!({})).await;
        let cancelled = close(&fixture, &other, "cancelled", "", "").await;
        assert_eq!(cancelled.status, 400, "{}", cancelled.body);
    }

    #[tokio::test]
    async fn cancel_closes_a_running_host_job_and_revokes_its_token() {
        let fixture = fixture().await;
        let job = open(&fixture, json!({})).await;
        let token = token_of(&fixture, &job);
        let runtime = &fixture.harness.runtime;

        let reply = fixture
            .browser_post(&format!("/dashboard/api/jobs/{job}/cancel"), &json!({}))
            .await;

        assert_eq!(reply.status, 200, "{}", reply.body);
        assert_eq!(json_of(&reply)["state"], "cancelled");
        assert!(
            json_of(&reply)["next_action"]
                .as_str()
                .unwrap()
                .contains("in the host")
        );
        assert!(
            runtime
                .ask_registry
                .validate_token(token.trim(), None)
                .is_err()
        );
        assert!(!fixture.harness.home.join("host-tokens").join(&job).exists());
        let late = close(&fixture, &job, "succeeded", "late", "m").await;
        assert_eq!(late.status, 409, "{}", late.body);
        assert_eq!(state_of(&fixture, &job).await, "cancelled");
    }

    #[tokio::test]
    async fn a_role_mention_reaches_a_host_job_of_any_agent_name() {
        let fixture = fixture().await;
        let job = open(&fixture, json!({})).await;
        let id = board(&fixture).await.id;
        fixture
            .post_on(&id, 2, "message", "for workers", &["role:worker"])
            .await;
        fixture
            .post_on(&id, 2, "message", "for reviewers", &["role:review"])
            .await;

        let reply = fixture
            .post(
                "/board/context",
                &json!({"token": token_of(&fixture, &job).trim()}),
            )
            .await;

        assert_eq!(reply.status, 200, "{}", reply.body);
        assert!(reply.body.contains("for workers"), "{}", reply.body);
        assert!(!reply.body.contains("for reviewers"), "{}", reply.body);
    }

    fn set_age(path: &Path, seconds: u64) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    /// A session transcript with one sub-agent transcript. Return both paths.
    fn transcripts(fixture: &Fixture, name: &str) -> (PathBuf, PathBuf) {
        let dir = fixture.harness.dir.path();
        let agents = dir.join(name).join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let agent = agents.join("agent-a1.jsonl");
        std::fs::write(&agent, "{}").unwrap();
        (dir.join(format!("{name}.jsonl")), agent)
    }

    #[tokio::test]
    async fn a_host_job_with_a_changing_transcript_outlives_its_lease_and_a_quiet_one_ends() {
        let fixture = fixture_with(2, None).await;
        let (busy_session, busy_agent) = transcripts(&fixture, "busy");
        let (quiet_session, quiet_agent) = transcripts(&fixture, "quiet");
        set_age(&quiet_agent, 60);
        // A main transcript and a file of another name are no activity.
        std::fs::write(&quiet_session, "{}").unwrap();
        std::fs::write(quiet_agent.with_file_name("other.jsonl"), "{}").unwrap();
        let busy = open(&fixture, json!({"transcript_path": busy_session})).await;
        let quiet = open(&fixture, json!({"transcript_path": quiet_session})).await;

        for _ in 0..16 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            set_age(&busy_agent, 0);
        }

        assert_eq!(state_of(&fixture, &busy).await, "running");
        assert_eq!(state_of(&fixture, &quiet).await, "interrupted");
        set_age(&busy_agent, 60);
        eventually(async || state_of(&fixture, &busy).await == "interrupted").await;
    }
}
