//! Port of `server/src/refract/api/http/steps.py`: the worker-facing `POST /steps` route for live attempt checklists.

use axum::Router;
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::api::http::common::{
    DashboardState, Req, error, handler, internal_server_error, json_response, loopback_route,
    runtime_error, store_failure,
};
use crate::api::http::read_worker_body;
use crate::scheduling::asks::AskError;
use crate::store::py_strip;

pub const STEP_STATUSES: [&str; 5] = ["pending", "in_progress", "done", "skipped", "failed"];
pub const MAX_STEPS: usize = 12;
pub const MAX_STEP_TITLE_LENGTH: usize = 80;

fn invalid(message: &str) -> Response {
    error(message, 400, "invalid_request", "", "")
}

/// The Unicode categories Cc, Zl, and Zp: the control characters and the line and paragraph separators.
fn forbidden_in_title(character: char) -> bool {
    character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
}

fn validate_step(item: &Value) -> Result<Value, Response> {
    let Some(map) = item.as_object() else {
        return Err(invalid("each step must have only title and status"));
    };
    if map.len() != 2 || !map.contains_key("title") || !map.contains_key("status") {
        return Err(invalid("each step must have only title and status"));
    }
    let Some(title) = map["title"].as_str() else {
        return Err(invalid("step title must be a string"));
    };
    if title.chars().any(forbidden_in_title) {
        return Err(invalid("step title must not contain control characters"));
    }
    if py_strip(title).is_empty() {
        return Err(invalid("step title must not be blank"));
    }
    if title.chars().count() > MAX_STEP_TITLE_LENGTH {
        return Err(invalid(&format!(
            "step title must be at most {MAX_STEP_TITLE_LENGTH} characters"
        )));
    }
    let status = map["status"].as_str();
    let Some(status) = status.filter(|status| STEP_STATUSES.contains(status)) else {
        return Err(invalid("step status is invalid"));
    };
    Ok(json!({"title": title, "status": status}))
}

fn fields(body: &Map<String, Value>) -> Result<(String, Value), Response> {
    let Some(token) = body
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
    else {
        return Err(invalid("token must be a non-empty string"));
    };
    let steps = body.get("steps").and_then(Value::as_array);
    let Some(steps) = steps.filter(|steps| (1..=MAX_STEPS).contains(&steps.len())) else {
        return Err(invalid(&format!(
            "steps must be a list of 1 to {MAX_STEPS} items"
        )));
    };
    let validated = steps
        .iter()
        .map(validate_step)
        .collect::<Result<Vec<_>, _>>()?;
    Ok((token.to_owned(), Value::Array(validated)))
}

async fn steps(state: DashboardState, mut request: Req) -> Response {
    let Some(runtime) = state.runtime.clone() else {
        return runtime_error();
    };
    let body = match read_worker_body(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let (token, validated) = match fields(&body) {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    match runtime.ask_registry.update_steps(&token, validated).await {
        Ok(_) => json_response(&json!({"ok": true}), 200),
        Err(AskError::Auth(_)) => error("Forbidden", 403, "forbidden", "", ""),
        Err(AskError::Store(failure)) => store_failure(&failure),
        Err(_) => internal_server_error(),
    }
}

pub fn steps_routes(state: &DashboardState) -> Router {
    Router::new().route(
        "/steps",
        loopback_route(state, vec![("POST", handler(steps))]),
    )
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::time::Duration;

    use super::*;
    use crate::api::http::common::{DashboardOptions, DashboardState};
    use crate::api::http::routes::dashboard_router;
    use crate::api::http::test_fixture::{Fixture, assert_error, json_of, steps_body};
    use crate::store::attempts::AttemptOutcome;

    fn step(title: &str, status: &str) -> Value {
        json!({"title": title, "status": status})
    }

    async fn stored_steps(fixture: &Fixture, job_id: &str) -> Option<Value> {
        fixture
            .harness
            .runtime
            .database
            .job_steps(job_id)
            .await
            .unwrap()
    }

    // ---- server/tests/test_steps.py: test_post_steps_updates_running_attempt_and_publishes_event ----

    #[tokio::test]
    async fn post_steps_updates_running_attempt_and_publishes_event() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let hub = fixture.harness.runtime.hub.clone();
        let steps = json!([
            step("Read target files", "done"),
            step("Kiểm tra bước 2 日本語", "in_progress"),
            step(&"a".repeat(80), "pending"),
            step("Skip optional check", "skipped"),
            step("Handle failed attempt", "failed"),
        ]);
        let subscription = hub.subscribe(["job-1"]);
        let reply = fixture
            .post("/steps", &steps_body(&token, steps.clone()))
            .await;
        assert_eq!((reply.status, json_of(&reply)), (200, json!({"ok": true})));
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(
            subscription.drain(),
            vec![("job-1".to_owned(), "steps".to_owned())]
        );
        assert_eq!(stored_steps(&fixture, "job-1").await, Some(steps));

        let twelve: Vec<Value> = (1..=12)
            .map(|index| step(&format!("Step {index}"), "pending"))
            .collect();
        subscription.clear();
        let reply = fixture
            .post("/steps", &steps_body(&token, json!(twelve)))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(stored_steps(&fixture, "job-1").await, Some(json!(twelve)));
    }

    // ---- test_post_steps_unchanged_list_skips_write_and_event ----

    #[tokio::test]
    async fn post_steps_unchanged_list_skips_write_and_event() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let database = fixture.harness.runtime.database.clone();
        database
            .write(|tx| {
                tx.execute_batch(
                    "CREATE TABLE update_log (attempt_id INTEGER); \
                     CREATE TRIGGER log_attempt_updates AFTER UPDATE ON attempts \
                     BEGIN INSERT INTO update_log VALUES (NEW.id); END",
                )
            })
            .await
            .unwrap();
        let writes = || async {
            database
                .read(|conn| {
                    conn.query_row("SELECT COUNT(*) FROM update_log", [], |row| {
                        row.get::<_, i64>(0)
                    })
                })
                .await
                .unwrap()
        };
        let first = json!([
            step("Write tests", "done"),
            step("Implement route", "in_progress")
        ]);
        let subscription = fixture.harness.runtime.hub.subscribe(["job-1"]);
        let reply = fixture
            .post("/steps", &steps_body(&token, first.clone()))
            .await;
        assert_eq!(reply.status, 200);
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(subscription.drain().len(), 1);
        subscription.clear();
        let before = writes().await;

        let reply = fixture
            .post("/steps", &steps_body(&token, first.clone()))
            .await;
        assert_eq!(reply.status, 200);
        assert!(!subscription.wait(Some(Duration::from_millis(50))).await);
        assert!(subscription.drain().is_empty());
        assert_eq!(writes().await, before);

        let second = json!([step("Write tests", "done"), step("Implement route", "done")]);
        let reply = fixture
            .post("/steps", &steps_body(&token, second.clone()))
            .await;
        assert_eq!(reply.status, 200);
        assert!(subscription.wait(Some(Duration::from_secs(1))).await);
        assert_eq!(writes().await, before + 1);
        assert_eq!(stored_steps(&fixture, "job-1").await, Some(second));
    }

    // ---- test_post_steps_rejects_invalid_inputs_with_400 ----

    fn invalid_bodies(token: &str) -> Vec<(&'static str, Vec<u8>)> {
        let json_bytes = |value: Value| value.to_string().into_bytes();
        let one = |title: Value, status: Value| {
            json_bytes(json!({"token": token, "steps": [{"title": title, "status": status}]}))
        };
        let pending = || json!("pending");
        let title = |text: &str| one(json!(text), pending());
        let valid = json!([{"title": "A", "status": "pending"}]);
        vec![
            ("empty_body", Vec::new()),
            ("bad_json", b"{bad-json".to_vec()),
            ("bad_utf8", vec![0xff, 0xfe]),
            ("non_object_json", b"[]".to_vec()),
            ("missing_token", json_bytes(json!({"steps": valid}))),
            (
                "empty_token",
                json_bytes(json!({"token": "", "steps": valid})),
            ),
            (
                "non_string_token",
                json_bytes(json!({"token": 123, "steps": valid})),
            ),
            ("missing_steps", json_bytes(json!({"token": token}))),
            (
                "non_list_steps",
                json_bytes(json!({"token": token, "steps": "not-a-list"})),
            ),
            (
                "zero_steps",
                json_bytes(json!({"token": token, "steps": []})),
            ),
            (
                "thirteen_steps",
                json_bytes(
                    json!({"token": token, "steps": (0..13).map(|index| step(&format!("Step {index}"), "pending")).collect::<Vec<_>>()}),
                ),
            ),
            (
                "non_dict_step",
                json_bytes(json!({"token": token, "steps": ["not-an-object"]})),
            ),
            (
                "extra_step_key",
                json_bytes(
                    json!({"token": token, "steps": [{"title": "A", "status": "pending", "extra": true}]}),
                ),
            ),
            (
                "missing_status",
                json_bytes(json!({"token": token, "steps": [{"title": "A"}]})),
            ),
            ("unknown_status", one(json!("A"), json!("running"))),
            ("non_string_status", one(json!("A"), json!(1))),
            (
                "missing_title",
                json_bytes(json!({"token": token, "steps": [{"status": "pending"}]})),
            ),
            ("non_string_title", one(json!(123), pending())),
            ("empty_title", title("")),
            ("whitespace_title", title("   ")),
            ("title_over_80", title(&"a".repeat(81))),
            ("title_newline", title("line1\nline2")),
            ("title_trailing_newline", title("trailing\n")),
            ("title_carriage_return", title("cr\rhere")),
            ("title_tab", title("tab\there")),
            ("title_nul", title("nul\u{0}here")),
            ("title_escape", title("esc\u{1b}here")),
            ("title_del", title("del\u{7f}here")),
            ("title_c1_control", title("c1\u{85}here")),
            ("title_line_separator", title("ls\u{2028}here")),
        ]
    }

    #[tokio::test]
    async fn post_steps_rejects_invalid_inputs_with_400() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let subscription = fixture.harness.runtime.hub.subscribe(["job-1"]);
        for (name, body) in invalid_bodies(&token) {
            let reply = fixture.post_bytes("/steps", &body, &[]).await;
            assert_eq!(reply.status, 400, "{name}: {}", reply.body);
            assert_eq!(json_of(&reply)["code"], "invalid_request", "{name}");
            assert!(!reply.body.contains(&token), "{name}");
        }
        assert!(subscription.drain().is_empty());
        assert_eq!(stored_steps(&fixture, "job-1").await, None);
    }

    #[tokio::test]
    async fn post_steps_names_the_failed_check() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let cases = [
            (
                json!({"token": token, "steps": []}),
                "steps must be a list of 1 to 12 items",
            ),
            (
                json!({"token": token, "steps": [{"title": "A"}]}),
                "each step must have only title and status",
            ),
            (
                json!({"token": token, "steps": [{"title": "A", "status": "running"}]}),
                "step status is invalid",
            ),
            (
                json!({"token": token, "steps": [{"title": 1, "status": "done"}]}),
                "step title must be a string",
            ),
            (
                json!({"token": token, "steps": [{"title": " ", "status": "done"}]}),
                "step title must not be blank",
            ),
            (
                json!({"token": token, "steps": [{"title": "a".repeat(81), "status": "done"}]}),
                "step title must be at most 80 characters",
            ),
            (
                json!({"token": token, "steps": [{"title": "a\nb", "status": "done"}]}),
                "step title must not contain control characters",
            ),
            (json!({"steps": []}), "token must be a non-empty string"),
        ];
        for (body, message) in cases {
            assert_error(
                &fixture.post("/steps", &body).await,
                400,
                "invalid_request",
                message,
            );
        }
        assert_error(
            &fixture.post_bytes("/steps", b"", &[]).await,
            400,
            "invalid_request",
            "Malformed request body",
        );
    }

    // ---- test_post_steps_rejects_unknown_revoked_and_unbound_tokens_with_403 ----

    #[tokio::test]
    async fn post_steps_rejects_unknown_revoked_and_unbound_tokens_with_403() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let steps = json!([step("Check auth", "in_progress")]);
        for bad in ["unknown-secret-token", "未知"] {
            let reply = fixture
                .post("/steps", &steps_body(bad, steps.clone()))
                .await;
            assert_error(&reply, 403, "forbidden", "Forbidden");
            assert!(!reply.body.contains(bad));
        }
        let unbound = fixture.harness.runtime.ask_registry.issue_token_with(
            "job-unbound",
            0.0,
            None,
            None,
            0.0,
        );
        let reply = fixture
            .post("/steps", &steps_body(&unbound, steps.clone()))
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
        assert!(!reply.body.contains(&unbound));

        fixture.harness.runtime.ask_registry.revoke_token("job-1");
        let subscription = fixture.harness.runtime.hub.subscribe(["job-1"]);
        let reply = fixture.post("/steps", &steps_body(&token, steps)).await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
        assert!(!reply.body.contains(&token));
        assert!(subscription.drain().is_empty());
        assert_eq!(stored_steps(&fixture, "job-1").await, None);
    }

    // ---- test_post_steps_rejects_non_running_attempt_with_403_and_changes_nothing ----

    #[tokio::test]
    async fn post_steps_rejects_non_running_attempt_with_403_and_changes_nothing() {
        let fixture = Fixture::start().await;
        let (attempt_1, token_1) = fixture.running_job("job-1").await;
        let initial = json!([step("Attempt one step", "in_progress")]);
        let reply = fixture
            .post("/steps", &steps_body(&token_1, initial.clone()))
            .await;
        assert_eq!(reply.status, 200);

        let database = &fixture.harness.runtime.database;
        database
            .finish_attempt(
                attempt_1,
                "failed",
                AttemptOutcome {
                    failure_kind: Some("transient".to_owned()),
                    replay_safe: true,
                    duration_ms: Some(10),
                    ..AttemptOutcome::default()
                },
            )
            .await
            .unwrap();
        let attempt_2 = database
            .begin_attempt("job-1", "primary", "retry", "", Some(false), "")
            .await
            .unwrap()
            .unwrap();
        assert_ne!(attempt_1, attempt_2);

        // The SQL state of the attempt rejects an old token that still points to attempt 1.
        let stale = fixture.harness.runtime.ask_registry.issue_token_with(
            "job-1",
            0.0,
            None,
            Some(attempt_1),
            0.0,
        );
        let subscription = fixture.harness.runtime.hub.subscribe(["job-1"]);
        let late = json!([step("Late write", "done")]);
        for candidate in [late.clone(), initial.clone()] {
            let reply = fixture.post("/steps", &steps_body(&stale, candidate)).await;
            assert_error(&reply, 403, "forbidden", "Forbidden");
        }
        assert!(subscription.drain().is_empty());
        assert_eq!(stored_steps(&fixture, "job-1").await, None);
    }

    // ---- test_post_steps_rejects_non_loopback_and_foreign_host ----

    #[tokio::test]
    async fn post_steps_rejects_non_loopback_and_foreign_host() {
        let remote = Fixture::start_as(Some("192.0.2.10".parse::<IpAddr>().unwrap())).await;
        let (_, token) = remote.running_job("job-1").await;
        let payload = steps_body(&token, json!([step("Step 1", "pending")]));
        assert_error(
            &remote.post("/steps", &payload).await,
            403,
            "forbidden",
            "Forbidden",
        );

        let local = Fixture::start().await;
        let reply = local
            .post_bytes(
                "/steps",
                payload.to_string().as_bytes(),
                &[("Host", "attacker.example")],
            )
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
    }

    // ---- test_post_steps_returns_503_when_runtime_inactive ----

    #[tokio::test]
    async fn post_steps_returns_503_when_runtime_inactive() {
        use crate::api::http::common::test_util::serve_as;
        use crate::api::mcp::app::test_http::request;
        let state = DashboardState::new(DashboardOptions::default());
        let address = serve_as(dashboard_router(state), None).await;
        let body = steps_body("tok", json!([step("Step 1", "pending")])).to_string();
        let reply = request(
            address,
            "POST",
            "/steps",
            &[("Content-Type", "application/json")],
            body.as_bytes(),
        )
        .await;
        assert_eq!(reply.status, 503);
        assert_eq!(json_of(&reply)["code"], "runtime_unavailable");
    }

    #[tokio::test]
    async fn a_method_other_than_post_is_not_allowed() {
        let fixture = Fixture::start().await;
        let reply = fixture.get("/steps").await;
        assert_eq!(reply.status, 405);
        assert_eq!(reply.header("allow"), Some("POST"));
    }
}
