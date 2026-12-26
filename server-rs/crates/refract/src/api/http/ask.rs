//! The worker-facing `POST /ask` route. The question state lives in
//! `scheduling/asks.rs`.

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

fn invalid(message: &str) -> Response {
    error(message, 400, "invalid_request", "", "")
}

/// Python truth of a JSON value, for the `body.get("job_id") or ...` chain.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The token, the question, and the optional job ID of the request.
fn fields(
    request: &Req,
    body: &Map<String, Value>,
) -> Result<(String, String, Option<String>), Response> {
    let token = body.get("token").and_then(Value::as_str);
    let question = body.get("question").and_then(Value::as_str);
    let job_id = match body.get("job_id").filter(|value| truthy(value)) {
        Some(value) => Some(value.clone()),
        None => request
            .header("x-refract-job-id")
            .filter(|value| !value.is_empty())
            .or_else(|| request.query("job_id"))
            .map(Value::String),
    };
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return Err(invalid("token must be a non-empty string"));
    };
    let Some(question) = question.filter(|question| !py_strip(question).is_empty()) else {
        return Err(invalid("question must be a non-empty string"));
    };
    let job_id = match job_id {
        None => None,
        Some(Value::String(text)) => Some(text),
        Some(_) => return Err(invalid("job_id must be a string")),
    };
    Ok((token.to_owned(), question.to_owned(), job_id))
}

async fn ask(state: DashboardState, mut request: Req) -> Response {
    let Some(runtime) = state.runtime.clone() else {
        return runtime_error();
    };
    let body = match read_worker_body(&mut request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let (token, question, job_id) = match fields(&request, &body) {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let timeout_s = runtime.config.ask_timeout_s as f64;
    match runtime
        .ask_registry
        .ask(&token, &question, timeout_s, job_id.as_deref())
        .await
    {
        Ok(answer) => json_response(&json!({"answer": answer}), 200),
        Err(AskError::Auth(_)) => error("Forbidden", 403, "forbidden", "", ""),
        Err(AskError::Conflict(_)) => error(
            "A question is already pending for this job",
            409,
            "conflict",
            "",
            "",
        ),
        Err(AskError::Store(failure)) => store_failure(&failure),
        Err(AskError::Invalid(_)) => internal_server_error(),
    }
}

pub fn ask_routes(state: &DashboardState) -> Router {
    Router::new().route("/ask", loopback_route(state, vec![("POST", handler(ask))]))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::api::http::test_fixture::{Fixture, assert_error, json_of};

    async fn wait_pending(fixture: &Fixture, job_id: &str) {
        let registry = &fixture.harness.runtime.ask_registry;
        tokio::time::timeout(Duration::from_secs(5), async {
            while registry.get_pending(job_id).await.unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("an open question");
    }

    #[tokio::test]
    async fn ask_returns_the_answer_of_the_coordinator() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let address = fixture.address;
        let body = json!({"token": token, "question": "Which file?"}).to_string();
        let asking = tokio::spawn(async move {
            crate::api::mcp::app::test_http::request(
                address,
                "POST",
                "/ask",
                &[("Content-Type", "application/json")],
                body.as_bytes(),
            )
            .await
        });
        wait_pending(&fixture, "job-1").await;
        let pending = fixture
            .harness
            .runtime
            .ask_registry
            .get_pending("job-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.text, "Which file?");
        let delivered = fixture
            .harness
            .runtime
            .ask_registry
            .deliver_answer("job-1", "one.py", None, "coordinator")
            .await
            .unwrap();
        assert!(delivered);
        let reply = asking.await.unwrap();
        assert_eq!(
            (reply.status, json_of(&reply)),
            (200, json!({"answer": "one.py"}))
        );
        assert!(reply.header("cache-control").is_none());
    }

    #[tokio::test]
    async fn a_second_question_of_a_job_is_a_conflict() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        let address = fixture.address;
        let body = json!({"token": token, "question": "First?"}).to_string();
        let asking = tokio::spawn(async move {
            crate::api::mcp::app::test_http::request(
                address,
                "POST",
                "/ask",
                &[("Content-Type", "application/json")],
                body.as_bytes(),
            )
            .await
        });
        wait_pending(&fixture, "job-1").await;
        let reply = fixture
            .post("/ask", &json!({"token": token, "question": "Second?"}))
            .await;
        assert_error(
            &reply,
            409,
            "conflict",
            "A question is already pending for this job",
        );
        let registry = &fixture.harness.runtime.ask_registry;
        registry
            .deliver_answer("job-1", "done", None, "coordinator")
            .await
            .unwrap();
        assert_eq!(json_of(&asking.await.unwrap())["answer"], "done");
    }

    #[tokio::test]
    async fn ask_checks_each_field_and_the_token() {
        let fixture = Fixture::start().await;
        let (_, token) = fixture.running_job("job-1").await;
        fixture.running_job("job-2").await;
        let cases = [
            (json!({"question": "q"}), "token must be a non-empty string"),
            (
                json!({"token": "", "question": "q"}),
                "token must be a non-empty string",
            ),
            (
                json!({"token": 5, "question": "q"}),
                "token must be a non-empty string",
            ),
            (
                json!({"token": token}),
                "question must be a non-empty string",
            ),
            (
                json!({"token": token, "question": "  "}),
                "question must be a non-empty string",
            ),
            (
                json!({"token": token, "question": "q", "job_id": 5}),
                "job_id must be a string",
            ),
        ];
        for (body, message) in cases {
            assert_error(
                &fixture.post("/ask", &body).await,
                400,
                "invalid_request",
                message,
            );
        }
        assert_error(
            &fixture.post_bytes("/ask", b"[]", &[]).await,
            400,
            "invalid_request",
            "Malformed request body",
        );
        let unknown = json!({"token": "nope", "question": "q"});
        assert_error(
            &fixture.post("/ask", &unknown).await,
            403,
            "forbidden",
            "Forbidden",
        );
        // A job ID that is not the job of the token is refused, from the body, the header, or the query.
        let body = json!({"token": token, "question": "q"});
        let mismatch = json!({"token": token, "question": "q", "job_id": "job-2"});
        assert_error(
            &fixture.post("/ask", &mismatch).await,
            403,
            "forbidden",
            "Forbidden",
        );
        let reply = fixture
            .post_bytes(
                "/ask",
                body.to_string().as_bytes(),
                &[("X-Refract-Job-Id", "job-2")],
            )
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
        let reply = fixture
            .post_bytes("/ask?job_id=job-2", body.to_string().as_bytes(), &[])
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
    }

    #[tokio::test]
    async fn ask_answers_503_without_a_runtime() {
        use crate::api::http::common::DashboardOptions;
        use crate::api::http::common::test_util::serve_as;
        let state = DashboardState::new(DashboardOptions::default());
        let address = serve_as(ask_routes(&state), None).await;
        let body = json!({"token": "t", "question": "q"}).to_string();
        let reply = crate::api::mcp::app::test_http::request(
            address,
            "POST",
            "/ask",
            &[("Content-Type", "application/json")],
            body.as_bytes(),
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
    async fn ask_is_for_loopback_clients_only() {
        let remote = Fixture::start_as(Some("192.0.2.10".parse().unwrap())).await;
        let reply = remote
            .post("/ask", &json!({"token": "t", "question": "q"}))
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
        let local = Fixture::start().await;
        let reply = local
            .post_bytes("/ask", b"{}", &[("Host", "attacker.example")])
            .await;
        assert_error(&reply, 403, "forbidden", "Forbidden");
        assert_eq!(local.get("/ask").await.status, 405);
    }
}
