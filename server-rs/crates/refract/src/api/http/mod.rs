//! The dashboard HTTP API: login, read routes, actions, server-sent events, the
//! board, steps, insights, ask, and session ask routes, and the embedded dashboard bundle. `routes::dashboard_router` joins
//! every route.

pub mod actions;
pub mod ask;
pub mod auth;
pub mod board_worker;
pub mod boards;
pub mod common;
pub mod events;
pub mod host_jobs;
pub mod insights;
pub mod memory;
pub mod overview;
pub mod repos;
pub mod routes;
pub mod session_ask;
pub mod steps;

use axum::Router;
use axum::response::Response;
use serde_json::{Map, Value};

use crate::api::http::common::{DashboardState, MALFORMED_BODY, Req, error};

/// The routes that the dashboard router adds to its own: boards, steps, insights, memory, ask, session ask, and the
/// board worker routes. They are more specific than the API fallback, so they win over it.
pub fn additional_routes(state: &DashboardState) -> Router {
    Router::new()
        .merge(boards::board_routes(state))
        .merge(board_worker::board_worker_routes(state))
        .merge(steps::steps_routes(state))
        .merge(ask::ask_routes(state))
        .merge(session_ask::session_ask_routes(state))
        .merge(host_jobs::host_job_routes(state))
        .merge(insights::stats_routes(state))
        .merge(memory::memory_routes(state))
}

/// Read a required UTF-8 JSON object from a worker POST request.
pub(crate) async fn read_worker_body(request: &mut Req) -> Result<Map<String, Value>, Response> {
    let malformed = || error(MALFORMED_BODY, 400, "invalid_request", "", "");
    let Ok(raw) = request.body_bytes().await else {
        return Err(malformed());
    };
    if raw.is_empty() {
        return Err(malformed());
    }
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(body)) => Ok(body),
        _ => Err(malformed()),
    }
}

#[cfg(test)]
pub(crate) mod test_fixture {
    //! A daemon of the dashboard router over one runtime, for the route tests of this phase.

    use std::net::{IpAddr, SocketAddr};

    use serde_json::{Value, json};

    use crate::api::http::common::test_util::serve_as;
    use crate::api::http::common::{DashboardOptions, DashboardState};
    use crate::api::http::routes::dashboard_router;
    use crate::api::mcp::app::test_http::{Reply, request};
    use crate::config::Config;
    use crate::runtime::RuntimeOptions;
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::store::boards::NewPost;
    use crate::store::jobs::NewJob;

    pub const ASK_TOKEN: &str = "ask-secret";

    pub struct Fixture {
        pub harness: Harness,
        pub address: SocketAddr,
    }

    impl Fixture {
        pub async fn start() -> Self {
            Self::start_as(None).await
        }

        /// A daemon whose every request carries the client address `client`.
        pub async fn start_as(client: Option<IpAddr>) -> Self {
            Self::start_with(RuntimeOptions::default(), client).await
        }

        /// A daemon over a runtime built with `options`, for example a moved clock.
        pub async fn start_custom(options: RuntimeOptions) -> Self {
            Self::start_with(options, None).await
        }

        async fn start_with(options: RuntimeOptions, client: Option<IpAddr>) -> Self {
            Self::build(options, |_| {}, client, false).await
        }

        /// A daemon with a changed config. It is started, so the host lease sweep runs.
        pub async fn start_tweaked(
            options: RuntimeOptions,
            tweak: impl FnOnce(&mut Config),
            client: Option<IpAddr>,
        ) -> Self {
            Self::build(options, tweak, client, true).await
        }

        async fn build(
            options: RuntimeOptions,
            tweak: impl FnOnce(&mut Config),
            client: Option<IpAddr>,
            start: bool,
        ) -> Self {
            let harness = Harness::build(ClosureDrivers::succeeding(), tweak, options, start).await;
            let state = DashboardState::new(DashboardOptions {
                runtime: Some(harness.runtime.clone()),
                ask_token: ASK_TOKEN.to_owned(),
                ..DashboardOptions::default()
            });
            let address = serve_as(dashboard_router(state), client).await;
            Self { harness, address }
        }

        pub async fn raw(
            &self,
            method: &str,
            path: &str,
            headers: &[(&str, &str)],
            body: &[u8],
        ) -> Reply {
            request(self.address, method, path, headers, body).await
        }

        pub async fn get(&self, path: &str) -> Reply {
            self.raw("GET", path, &[], b"").await
        }

        /// A worker or hook POST: a JSON body and no CSRF headers.
        pub async fn post(&self, path: &str, body: &Value) -> Reply {
            self.post_bytes(path, body.to_string().as_bytes(), &[])
                .await
        }

        pub async fn post_bytes(&self, path: &str, body: &[u8], extra: &[(&str, &str)]) -> Reply {
            let mut headers = vec![("Content-Type", "application/json")];
            headers.extend_from_slice(extra);
            self.raw("POST", path, &headers, body).await
        }

        /// A POST of the dashboard page: the CSRF headers.
        pub async fn browser_post(&self, path: &str, body: &Value) -> Reply {
            let origin = format!("http://{}", self.address);
            let headers = [
                ("Origin", origin.as_str()),
                ("X-Refract-Dashboard", "1"),
                ("Content-Type", "application/json"),
            ];
            self.raw("POST", path, &headers, body.to_string().as_bytes())
                .await
        }

        /// A POST of the hook with the ask token.
        pub async fn hook_post(&self, path: &str, body: &Value) -> Reply {
            let bearer = format!("Bearer {ASK_TOKEN}");
            let headers = [
                ("Content-Type", "application/json"),
                ("Authorization", bearer.as_str()),
            ];
            self.raw("POST", path, &headers, body.to_string().as_bytes())
                .await
        }

        fn new_job(&self, job_id: &str, board: Option<(&str, i64)>) -> NewJob {
            NewJob {
                job_id: job_id.to_owned(),
                project_id: self.harness.project.id.clone(),
                agent: "worker".to_owned(),
                profile: "balanced".to_owned(),
                prompt: "work".to_owned(),
                plan_json: "{}".to_owned(),
                session: "main".to_owned(),
                fresh: true,
                board_id: board.map(|(board_id, _)| board_id.to_owned()),
                phase: board.map(|(_, phase)| phase),
                ..NewJob::default()
            }
        }

        /// A running job with a running attempt. Return the attempt ID and the ask token of the attempt.
        pub async fn running_job(&self, job_id: &str) -> (i64, String) {
            self.running_with(self.new_job(job_id, None)).await
        }

        /// A running job on phase `phase` of the board `board_id`.
        pub async fn board_job(&self, job_id: &str, board_id: &str, phase: i64) -> (i64, String) {
            self.running_with(self.new_job(job_id, Some((board_id, phase))))
                .await
        }

        async fn running_with(&self, job: NewJob) -> (i64, String) {
            let database = &self.harness.runtime.database;
            let job_id = job.job_id.clone();
            database.create_job(job).await.unwrap();
            database.start_job(&job_id).await.unwrap();
            let attempt_id = database
                .begin_attempt(&job_id, "primary", "initial", "", Some(true), "")
                .await
                .unwrap()
                .unwrap();
            let token = self.harness.runtime.ask_registry.issue_token_with(
                &job_id,
                0.0,
                None,
                Some(attempt_id),
                0.0,
            );
            (attempt_id, token)
        }

        pub async fn post_on(
            &self,
            board_id: &str,
            phase: i64,
            kind: &str,
            body: &str,
            mentions: &[&str],
        ) -> i64 {
            self.harness
                .runtime
                .database
                .add_post(
                    board_id,
                    NewPost {
                        phase: Some(phase),
                        author_kind: "coordinator".to_owned(),
                        author_job_id: None,
                        kind: kind.to_owned(),
                        body: body.to_owned(),
                        mentions: mentions.iter().map(|item| (*item).to_owned()).collect(),
                    },
                )
                .await
                .unwrap()
                .id
        }
    }

    pub fn json_of(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("not JSON: {}", reply.body))
    }

    /// Check the status, the code, and the message of an error reply.
    pub fn assert_error(reply: &Reply, status: u16, code: &str, message: &str) {
        assert_eq!(reply.status, status, "{}", reply.body);
        let body = json_of(reply);
        assert_eq!(body["code"], code, "{}", reply.body);
        assert_eq!(body["error"], message, "{}", reply.body);
    }

    pub fn steps_body(token: &str, steps: Value) -> Value {
        json!({"token": token, "steps": steps})
    }
}
