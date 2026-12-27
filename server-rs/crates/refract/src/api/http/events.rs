//! `GET /dashboard/api/events`, the hub signals as server-sent events.
//!
//! The stream sends `: connected` first, then one `data: {"job_id", "kind"}` frame for each hub signal, and `: keepalive` after 15 seconds
//! with no signal. A subscriber that fell more than the backlog behind gets one `resync` frame: the client must read
//! the state again. The stream ends when the daemon closes.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use futures_util::{Stream, StreamExt};

use crate::api::http::common::{
    DashboardState, Req, SESSION_COOKIE, api_runtime, check_same_origin_get, dashboard_route,
    handler,
};
use crate::scheduling::hub::Subscription;

pub const KEEPALIVE_S: f64 = 15.0;
pub const RESYNC: &str = "resync";
const CONNECTED_FRAME: &str = ": connected\n\n";
const KEEPALIVE_FRAME: &str = ": keepalive\n\n";

/// Python `json.dumps` writes a character outside ASCII as a `\u` escape.
fn escape_non_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() {
            out.push(character);
        } else {
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// One `data:` frame.
pub fn frame(job_id: &str, kind: &str) -> String {
    let body = serde_json::json!({"job_id": job_id, "kind": kind});
    format!("data: {}\n\n", escape_non_ascii(&body.to_string()))
}

struct Stage {
    subscription: Subscription,
    is_closing: Box<dyn Fn() -> bool + Send>,
    keepalive: Duration,
    pending: VecDeque<String>,
    connected: bool,
}

/// One frame for each hub signal. The stream ends on daemon shutdown.
///
/// The subscription is released when the stream ends or is dropped, so a client that disconnects frees it.
pub fn event_stream(
    subscription: Subscription,
    is_closing: impl Fn() -> bool + Send + 'static,
    keepalive: Duration,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send {
    let stage = Stage {
        subscription,
        is_closing: Box::new(is_closing),
        keepalive,
        pending: VecDeque::new(),
        connected: false,
    };
    futures_util::stream::unfold(stage, |mut stage| async move {
        if !stage.connected {
            stage.connected = true;
            return Some((Ok(Bytes::from_static(CONNECTED_FRAME.as_bytes())), stage));
        }
        loop {
            if let Some(next) = stage.pending.pop_front() {
                return Some((Ok(Bytes::from(next)), stage));
            }
            if (stage.is_closing)() {
                return None;
            }
            let woken = stage.subscription.wait(Some(stage.keepalive)).await;
            // Clear before draining: a signal that lands in between sets the wake flag again.
            stage.subscription.clear();
            for (job_id, kind) in stage.subscription.drain() {
                stage.pending.push_back(frame(&job_id, &kind));
            }
            if stage.subscription.take_overflow() {
                stage.pending.push_back(frame("", RESYNC));
            }
            if !woken {
                stage.pending.push_back(KEEPALIVE_FRAME.to_owned());
            }
        }
    })
}

async fn events(state: DashboardState, request: Req) -> Response {
    if let Some(rejection) = check_same_origin_get(&state, &request) {
        return rejection;
    }
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    // The subscription exists before the response starts, so no signal is lost at stream start.
    let subscription = runtime.hub.subscribe_all();
    let stream = event_stream(
        subscription,
        move || runtime.closing(),
        Duration::from_secs_f64(KEEPALIVE_S),
    );
    // The access rule ran at the start only. A logout or an expiry ends the stream before its next frame.
    let session = request
        .remote_client(&state)
        .then(|| request.cookie(SESSION_COOKIE));
    let stream = stream.take_while(move |_| {
        let open = session
            .as_ref()
            .is_none_or(|id| state.sessions.valid(id.as_deref()));
        std::future::ready(open)
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub fn event_routes(state: &DashboardState) -> Router {
    Router::new().route(
        "/dashboard/api/events",
        dashboard_route(state, true, vec![("GET", handler(events))]),
    )
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::api::http::common::DashboardOptions;
    use crate::api::http::common::test_util::serve_as;
    use crate::api::http::routes::dashboard_router;
    use crate::api::mcp::app::test_http::request;
    use crate::runtime::test_support::{ClosureDrivers, Harness};
    use crate::scheduling::hub::Hub;

    type Frames = Pin<Box<dyn Stream<Item = Result<Bytes, Infallible>> + Send>>;

    fn stream_of(hub: &Arc<Hub>, closing: Arc<AtomicBool>, keepalive: Duration) -> Frames {
        Box::pin(event_stream(
            hub.subscribe_all(),
            move || closing.load(Ordering::SeqCst),
            keepalive,
        ))
    }

    async fn next(stream: &mut Frames) -> String {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("a frame within 5 seconds")
            .expect("the stream is open")
            .unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    }

    fn payload(frame: &str) -> Value {
        serde_json::from_str(frame.strip_prefix("data: ").unwrap().trim()).unwrap()
    }

    async fn until(mut condition: impl FnMut() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the condition never held");
    }

    #[test]
    fn frames_use_the_python_json_dumps_text() {
        assert_eq!(
            frame("job-1", "terminal"),
            "data: {\"job_id\":\"job-1\",\"kind\":\"terminal\"}\n\n"
        );
        assert_eq!(
            frame("", RESYNC),
            "data: {\"job_id\":\"\",\"kind\":\"resync\"}\n\n"
        );
        let accented = format!("j{}", char::from_u32(0xe9).unwrap());
        assert_eq!(
            frame(&accented, "x"),
            "data: {\"job_id\":\"j\\u00e9\",\"kind\":\"x\"}\n\n"
        );
        let emoji = char::from_u32(0x1f600).unwrap().to_string();
        assert_eq!(
            frame(&emoji, "x"),
            "data: {\"job_id\":\"\\ud83d\\ude00\",\"kind\":\"x\"}\n\n"
        );
        assert_eq!(KEEPALIVE_S, 15.0);
        assert_eq!(RESYNC, "resync");
    }

    #[tokio::test]
    async fn the_stream_delivers_a_signal_and_ends_on_closing() {
        let hub = Hub::new();
        let closing = Arc::new(AtomicBool::new(false));
        let mut stream = stream_of(&hub, closing.clone(), Duration::from_millis(50));
        assert_eq!(next(&mut stream).await, ": connected\n\n");
        hub.publish("job-1", "terminal");
        assert_eq!(
            payload(&next(&mut stream).await),
            json!({"job_id": "job-1", "kind": "terminal"})
        );
        closing.store(true, Ordering::SeqCst);
        hub.wake(None);
        while tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_some()
        {}
        drop(stream);
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn a_remote_stream_ends_when_its_session_ends() {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            remote_access: true,
            ..DashboardOptions::default()
        });
        let client = IpAddr::from([203, 0, 113, 5]);
        let address = serve_as(dashboard_router(state.clone()), Some(client)).await;
        let session = state.sessions.create();
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let head = format!(
            "GET /dashboard/api/events HTTP/1.1\r\nHost: {address}\r\nCookie: refract_session={session}\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0; 1024];
        while !String::from_utf8_lossy(&seen).contains(": connected") {
            let read = stream.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0);
            seen.extend_from_slice(&chunk[..read]);
        }
        state.sessions.revoke(Some(&session));
        harness.runtime.hub.publish("job-after-logout", "queued");
        // The last chunk of a chunked response ends the stream.
        while !seen.ends_with(b"0\r\n\r\n") {
            let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .expect("the stream ends after the session ends")
                .unwrap();
            assert_ne!(read, 0);
            seen.extend_from_slice(&chunk[..read]);
        }
        let text = String::from_utf8_lossy(&seen);
        assert!(!text.contains("job-after-logout"), "{text}");
    }

    #[tokio::test]
    async fn an_idle_stream_sends_keepalive() {
        let hub = Hub::new();
        let mut stream = stream_of(
            &hub,
            Arc::new(AtomicBool::new(false)),
            Duration::from_millis(10),
        );
        next(&mut stream).await;
        assert_eq!(next(&mut stream).await, ": keepalive\n\n");
        assert_eq!(next(&mut stream).await, ": keepalive\n\n");
        drop(stream);
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn a_signal_does_not_cause_a_keepalive() {
        let hub = Hub::new();
        let mut stream = stream_of(
            &hub,
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(30),
        );
        next(&mut stream).await;
        hub.publish("job-2", "queued");
        let frame = next(&mut stream).await;
        assert_eq!(
            payload(&frame),
            json!({"job_id": "job-2", "kind": "queued"})
        );
    }

    #[tokio::test]
    async fn dropping_the_stream_releases_the_subscription() {
        let hub = Hub::new();
        let mut stream = stream_of(
            &hub,
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(30),
        );
        next(&mut stream).await;
        assert_eq!(hub.subscriber_count(), 1);
        drop(stream);
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn a_blocked_consumer_gets_one_resync_after_backlog_overflow() {
        let hub = Hub::new();
        let mut stream = stream_of(
            &hub,
            Arc::new(AtomicBool::new(false)),
            Duration::from_millis(500),
        );
        assert_eq!(next(&mut stream).await, ": connected\n\n");
        for n in 0..1500 {
            hub.publish(&format!("job-{n}"), "queued");
        }
        let mut frames = Vec::new();
        for _ in 0..1025 {
            frames.push(next(&mut stream).await);
        }
        assert!(frames.iter().all(|frame| frame.starts_with("data: ")));
        assert_eq!(
            payload(frames.last().unwrap()),
            json!({"job_id": "", "kind": RESYNC})
        );
        assert!(
            frames[..1024]
                .iter()
                .all(|frame| payload(frame)["kind"] == "queued")
        );
        assert_eq!(payload(&frames[0])["job_id"], "job-476");
        assert_eq!(payload(&frames[1023])["job_id"], "job-1499");
        // No second resync follows: the next frame is a keep-alive.
        assert_eq!(next(&mut stream).await, ": keepalive\n\n");
    }

    async fn dashboard(client: Option<IpAddr>) -> (Harness, SocketAddr) {
        let harness = Harness::idle(ClosureDrivers::succeeding()).await;
        let state = DashboardState::new(DashboardOptions {
            runtime: Some(harness.runtime.clone()),
            ..DashboardOptions::default()
        });
        let address = serve_as(dashboard_router(state), client).await;
        (harness, address)
    }

    #[tokio::test]
    async fn the_route_streams_frames_over_http_and_frees_the_subscription_when_the_client_leaves()
    {
        let (harness, address) = dashboard(None).await;
        let hub = harness.runtime.hub.clone();
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let head = format!("GET /dashboard/api/events HTTP/1.1\r\nHost: {address}\r\n\r\n");
        client.write_all(head.as_bytes()).await.unwrap();
        until(|| hub.subscriber_count() == 1).await;
        hub.publish("job-9", "terminal");
        let mut received = String::new();
        let mut buffer = [0u8; 4096];
        while !received.contains("job-9") {
            let read = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buffer))
                .await
                .unwrap()
                .unwrap();
            assert!(read > 0, "the stream ended early: {received}");
            received.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        let lower = received.to_lowercase();
        assert!(received.starts_with("HTTP/1.1 200"), "{received}");
        assert!(
            lower.contains("content-type: text/event-stream; charset=utf-8"),
            "{received}"
        );
        assert!(lower.contains("cache-control: no-store"));
        assert!(lower.contains("x-accel-buffering: no"));
        assert!(received.contains(": connected"));
        drop(client);
        until(|| hub.subscriber_count() == 0).await;
    }

    #[tokio::test]
    async fn the_route_ends_the_stream_when_the_runtime_closes() {
        let (harness, address) = dashboard(None).await;
        let hub = harness.runtime.hub.clone();
        let pending = tokio::spawn(async move {
            request(address, "GET", "/dashboard/api/events", &[], b"").await
        });
        until(|| hub.subscriber_count() == 1).await;
        let _ = harness.runtime.shutdown_if_idle(true).await;
        let reply = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.status, 200);
        assert!(reply.body.starts_with(": connected"), "{}", reply.body);
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn the_route_refuses_a_foreign_client_or_host_without_a_subscription() {
        let (harness, address) = dashboard(None).await;
        let reply = request(
            address,
            "GET",
            "/dashboard/api/events",
            &[("Host", "evil.example:8765")],
            b"",
        )
        .await;
        assert_eq!(reply.status, 403);
        assert!(reply.body.contains("forbidden"));
        let (remote_harness, remote) = dashboard(Some(IpAddr::from([192, 0, 2, 10]))).await;
        let reply = request(remote, "GET", "/dashboard/api/events", &[], b"").await;
        assert_eq!(reply.status, 403);
        assert!(reply.body.contains("forbidden"));
        assert_eq!(harness.runtime.hub.subscriber_count(), 0);
        assert_eq!(remote_harness.runtime.hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn the_route_refuses_a_foreign_origin_and_cross_site_fetch() {
        let (harness, address) = dashboard(None).await;
        let other_port = format!("http://127.0.0.1:{}", address.port() + 1);
        let cases: Vec<Vec<(&str, &str)>> = vec![
            vec![("Origin", "http://evil.example")],
            vec![("Origin", other_port.as_str())],
            vec![("Origin", "null")],
            vec![("Sec-Fetch-Site", "cross-site")],
            vec![("Sec-Fetch-Site", "same-site")],
        ];
        for headers in cases {
            let reply = request(address, "GET", "/dashboard/api/events", &headers, b"").await;
            assert_eq!(reply.status, 403, "{headers:?}");
            assert!(reply.body.contains("csrf_rejected"), "{headers:?}");
        }
        assert_eq!(harness.runtime.hub.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn the_route_allows_same_origin_and_absent_headers() {
        for index in 0..3 {
            let (harness, address) = dashboard(None).await;
            let hub = harness.runtime.hub.clone();
            let origin = format!("http://{address}");
            let pending = tokio::spawn(async move {
                let headers: Vec<(&str, &str)> = match index {
                    0 => vec![],
                    1 => vec![("Sec-Fetch-Site", "same-origin")],
                    _ => vec![("Origin", origin.as_str())],
                };
                request(address, "GET", "/dashboard/api/events", &headers, b"").await
            });
            until(|| hub.subscriber_count() == 1).await;
            let _ = harness.runtime.shutdown_if_idle(true).await;
            let reply = tokio::time::timeout(Duration::from_secs(5), pending)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.status, 200, "case {index}");
        }
    }
}
