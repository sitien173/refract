//! Port of `server/src/refract/api/http/auth.py`: the dashboard login routes: login, logout, and session status for remote mode.
//!
//! No route logs the token or a session ID.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde_json::{Value, json};

use crate::api::http::common::{
    DashboardState, MAX_CSRF_DRAIN_BYTES, Req, SESSION_COOKIE, SESSION_MAX_AGE_S,
    api_error_recovery, api_error_unchanged, api_json_response, check_csrf, check_same_origin_get,
    constant_time_eq, dashboard_route, handler, parse_json_body,
};
use crate::config::inspection::utc_parts;

const COOKIE_PATH: &str = "/dashboard";
const NO_SESSION: &str = "No session was created.";

fn no_content(cookie: String) -> Response {
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = axum::http::StatusCode::NO_CONTENT;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        headers.append(header::SET_COOKIE, value);
    }
    response
}

fn token_matches(state: &DashboardState, supplied: Option<&Value>) -> bool {
    let expected = state.login_token().as_bytes();
    match supplied {
        Some(Value::String(text)) if !expected.is_empty() => {
            constant_time_eq(text.as_bytes(), expected)
        }
        _ => false,
    }
}

/// The current time as an HTTP date, the `expires` of a deleted cookie.
fn http_date_now() -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let (year, month, day, hour, minute, second) = utc_parts(seconds);
    let weekday = (seconds.div_euclid(86_400) + 4).rem_euclid(7) as usize;
    format!(
        "{}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
        DAYS[weekday],
        MONTHS[month as usize - 1]
    )
}

async fn login(state: DashboardState, mut request: Req) -> Response {
    if let Some(rejection) = check_csrf(&state, &request) {
        request.drain_body(MAX_CSRF_DRAIN_BYTES).await;
        return rejection;
    }
    if !state.remote_access() {
        return api_error_unchanged("Login is not enabled", 404, "login_disabled", NO_SESSION);
    }
    let body = match parse_json_body(&mut request, NO_SESSION).await {
        Ok(body) => body,
        Err(rejection) => return rejection,
    };
    if !token_matches(&state, body.get("token")) {
        tracing::warn!(event = "dashboard.login_failed", "Dashboard login failed");
        return api_error_recovery(
            "Invalid token",
            401,
            "invalid_token",
            NO_SESSION,
            "Use the MCP token from the Refract home directory on the daemon host.",
        );
    }
    let session = state.sessions.create();
    let cookie = format!(
        "{SESSION_COOKIE}={session}; HttpOnly; Max-Age={}; Path={COOKIE_PATH}; SameSite=strict",
        SESSION_MAX_AGE_S as u64
    );
    tracing::info!(event = "dashboard.login", "Dashboard login");
    no_content(cookie)
}

async fn logout(state: DashboardState, mut request: Req) -> Response {
    if let Some(rejection) = check_csrf(&state, &request) {
        request.drain_body(MAX_CSRF_DRAIN_BYTES).await;
        return rejection;
    }
    state
        .sessions
        .revoke(request.cookie(SESSION_COOKIE).as_deref());
    let cookie = format!(
        "{SESSION_COOKIE}=\"\"; expires={}; HttpOnly; Max-Age=0; Path={COOKIE_PATH}; SameSite=strict",
        http_date_now()
    );
    tracing::info!(event = "dashboard.logout", "Dashboard logout");
    no_content(cookie)
}

async fn session(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let login_required = request.remote_client(&state);
    let authenticated = login_required
        && state
            .sessions
            .valid(request.cookie(SESSION_COOKIE).as_deref());
    api_json_response(&json!({"login_required": login_required, "authenticated": authenticated}))
}

/// The login routes. They need no session.
pub fn auth_routes(state: &DashboardState) -> Router {
    Router::new()
        .route(
            "/dashboard/api/login",
            dashboard_route(state, false, vec![("POST", handler(login))]),
        )
        .route(
            "/dashboard/api/logout",
            dashboard_route(state, false, vec![("POST", handler(logout))]),
        )
        .route(
            "/dashboard/api/session",
            dashboard_route(state, false, vec![("GET", handler(session))]),
        )
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::api::http::common::DashboardOptions;
    use crate::api::http::common::test_util::{POST_HEADERS, remote_state, serve_as};
    use crate::api::mcp::app::test_http::request;

    const REMOTE: [u8; 4] = [10, 0, 0, 9];

    fn headers_with_cookie(cookie: &str) -> Vec<(&str, &str)> {
        let mut headers = POST_HEADERS.to_vec();
        headers.push(("cookie", cookie));
        headers
    }

    async fn daemon(state: &DashboardState, client: Option<IpAddr>) -> std::net::SocketAddr {
        serve_as(auth_routes(state), client).await
    }

    #[tokio::test]
    async fn login_answers_404_when_remote_access_is_off() {
        let state = DashboardState::default();
        let address = daemon(&state, None).await;
        let reply = request(
            address,
            "POST",
            "/dashboard/api/login",
            &POST_HEADERS,
            br#"{"token": "x"}"#,
        )
        .await;
        assert_eq!(reply.status, 404);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(body["code"], "login_disabled");
        assert_eq!(body["error"], "Login is not enabled");
        assert_eq!(reply.header("set-cookie"), None);
    }

    #[tokio::test]
    async fn login_rejects_a_bad_or_missing_token_without_a_cookie() {
        let state = remote_state();
        let address = daemon(&state, None).await;
        for body in [
            &br#"{"token": "wrong"}"#[..],
            br#"{"token": 5}"#,
            b"{}",
            b"",
        ] {
            let reply = request(address, "POST", "/dashboard/api/login", &POST_HEADERS, body).await;
            assert_eq!(reply.status, 401, "{body:?}");
            let value: Value = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(value["code"], "invalid_token");
            assert_eq!(reply.header("set-cookie"), None);
        }
        let reply = request(
            address,
            "POST",
            "/dashboard/api/login",
            &POST_HEADERS,
            b"[1]",
        )
        .await;
        assert_eq!(reply.status, 400);
    }

    #[tokio::test]
    async fn login_with_the_token_sets_the_session_cookie_and_status_reports_it() {
        let state = remote_state();
        let address = daemon(&state, Some(IpAddr::from(REMOTE))).await;
        let reply = request(
            address,
            "POST",
            "/dashboard/api/login",
            &POST_HEADERS,
            br#"{"token": "login-secret"}"#,
        )
        .await;
        assert_eq!(reply.status, 204);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let cookie = reply.header("set-cookie").unwrap().to_owned();
        let (pair, attributes) = cookie.split_once("; ").unwrap();
        assert!(pair.starts_with("refract_session="));
        assert_eq!(pair.len(), "refract_session=".len() + 43);
        assert_eq!(
            attributes,
            "HttpOnly; Max-Age=604800; Path=/dashboard; SameSite=strict"
        );
        assert!(state.sessions.valid(pair.strip_prefix("refract_session=")));

        let reply = request(address, "GET", "/dashboard/api/session", &[], b"").await;
        let value: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            value,
            json!({"login_required": true, "authenticated": false})
        );
        let reply = request(
            address,
            "GET",
            "/dashboard/api/session",
            &[("Cookie", pair)],
            b"",
        )
        .await;
        let value: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            value,
            json!({"login_required": true, "authenticated": true})
        );
    }

    #[tokio::test]
    async fn a_loopback_client_never_needs_a_login() {
        let state = remote_state();
        let address = daemon(&state, None).await;
        let reply = request(address, "GET", "/dashboard/api/session", &[], b"").await;
        let value: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            value,
            json!({"login_required": false, "authenticated": false})
        );
    }

    #[tokio::test]
    async fn logout_revokes_the_session_and_clears_the_cookie() {
        let state = remote_state();
        let address = daemon(&state, Some(IpAddr::from(REMOTE))).await;
        let id = state.sessions.create();
        let cookie = format!("refract_session={id}");
        let reply = request(
            address,
            "POST",
            "/dashboard/api/logout",
            &headers_with_cookie(&cookie),
            b"",
        )
        .await;
        assert_eq!(reply.status, 204);
        let cleared = reply.header("set-cookie").unwrap();
        assert!(
            cleared.starts_with("refract_session=\"\"; expires="),
            "{cleared}"
        );
        assert!(
            cleared.ends_with(" GMT; HttpOnly; Max-Age=0; Path=/dashboard; SameSite=strict"),
            "{cleared}"
        );
        assert!(!state.sessions.valid(Some(&id)));
    }

    #[tokio::test]
    async fn login_and_logout_reject_a_post_without_csrf_headers_and_drain_the_body() {
        let state = remote_state();
        let address = daemon(&state, None).await;
        let big = vec![b'x'; 300_000];
        for path in ["/dashboard/api/login", "/dashboard/api/logout"] {
            let reply = request(
                address,
                "POST",
                path,
                &[("Content-Type", "application/json")],
                &big,
            )
            .await;
            assert_eq!(reply.status, 403, "{path}");
            assert!(reply.body.contains("csrf_rejected"));
        }
    }

    #[tokio::test]
    async fn an_unconfigured_login_token_never_matches() {
        let state = DashboardState::new(DashboardOptions {
            remote_access: true,
            ..DashboardOptions::default()
        });
        let address = daemon(&state, None).await;
        let reply = request(
            address,
            "POST",
            "/dashboard/api/login",
            &POST_HEADERS,
            br#"{"token": ""}"#,
        )
        .await;
        assert_eq!(reply.status, 401);
    }

    #[test]
    fn http_date_now_has_the_rfc_7231_shape() {
        let date = http_date_now();
        let parts: Vec<&str> = date.split(' ').collect();
        assert_eq!(parts.len(), 6, "{date}");
        assert!(parts[0].ends_with(',') && parts[0].len() == 4);
        assert_eq!(parts[5], "GMT");
        assert_eq!(parts[4].len(), 8);
    }
}
