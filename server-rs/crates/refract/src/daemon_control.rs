//! Daemon control primitives of the stop, restart, status, and
//! service commands, plus the loopback HTTP helper of the CLI. Callers own the wording: helpers here return statuses
//! and take timeouts as parameters.

use std::io::{self, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::api::mcp::app::connect_host;
use crate::config::{DEFAULT_PORT, refract_home};

pub const DAEMON_FILE: &str = "daemon.json";
pub const MAX_REPLY_BYTES: u64 = 64 * 1024;
pub const SHUTDOWN_POST_TIMEOUT: Duration = Duration::from_secs(5);
pub const STOP_WAIT: Duration = Duration::from_secs(10);
pub const FORCED_STOP_WAIT: Duration = Duration::from_secs(30);
pub const START_WAIT: Duration = Duration::from_secs(10);
pub const POLL: Duration = Duration::from_millis(100);

/// The content of `daemon.json`. It has no `Debug`, so the token cannot reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct DaemonFile {
    pub token: String,
    pub host: String,
    pub port: u16,
    pub pid: Option<i64>,
}

/// Why a request to the daemon failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownFailure {
    Http(u16),
    Timeout,
    Unreachable,
}

/// The outcome of the shutdown request.
#[derive(Debug, PartialEq, Eq)]
pub enum Shutdown {
    Reply(Vec<u8>),
    /// Nothing is listening.
    Gone,
    Failed(ShutdownFailure),
}

/// An HTTP reply of any status.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub reason: String,
    pub body: Vec<u8>,
}

impl Reply {
    /// Python `urlopen` raises `HTTPError` for every other status.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Why no HTTP reply arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    Refused,
    Timeout,
    Other,
}

fn transport_error(error: &ureq::Error) -> TransportError {
    match error {
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::Io(error) => match error.kind() {
            io::ErrorKind::ConnectionRefused => TransportError::Refused,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => TransportError::Timeout,
            _ => TransportError::Other,
        },
        _ => TransportError::Other,
    }
}

/// Send one request without proxies, so a token only ever goes to the daemon. A `body` makes it a POST. At most
/// `limit` bytes of the reply are read.
pub fn request(
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
    limit: u64,
) -> Result<Reply, TransportError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let sent = match body {
        Some(body) => {
            let mut request = agent.post(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send(body)
        }
        None => {
            let mut request = agent.get(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.call()
        }
    };
    let response = sent.map_err(|error| transport_error(&error))?;
    let status = response.status();
    let mut read = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(limit)
        .read_to_end(&mut read)
        .map_err(|_| TransportError::Other)?;
    Ok(Reply {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        body: read,
    })
}

fn read_json() -> Option<Value> {
    let text = std::fs::read_to_string(refract_home().join(DAEMON_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn endpoint_of(data: &Value) -> Option<(String, u16)> {
    let host = data.get("host")?.as_str().filter(|host| !host.is_empty())?;
    let port = u16::try_from(data.get("port")?.as_u64()?).ok()?;
    (port != 0).then(|| (host.to_owned(), port))
}

pub fn read_daemon_file() -> Option<DaemonFile> {
    let data = read_json()?;
    let token = data
        .get("token")?
        .as_str()
        .filter(|token| !token.is_empty())?;
    let (host, port) = endpoint_of(&data)?;
    Some(DaemonFile {
        token: token.to_owned(),
        host,
        port,
        pid: data.get("pid").and_then(Value::as_i64),
    })
}

/// Read only `host` and `port` from daemon.json, without the token.
pub fn read_daemon_endpoint() -> Option<(String, u16)> {
    endpoint_of(&read_json()?)
}

pub fn netloc(host: &str, port: u16) -> String {
    // A configured IPv6 host can come with its brackets.
    let host = host.trim_matches(['[', ']']);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn port_open(host: &str, port: u16) -> bool {
    let host = connect_host(host);
    let Ok(addresses) = (host.trim_matches(['[', ']']), port).to_socket_addrs() else {
        return false;
    };
    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok())
}

/// The `refract status` probe: any HTTP reply means running.
pub fn daemon_answers(host: &str, port: u16) -> bool {
    let url = format!("http://{}/mcp", netloc(&connect_host(host), port));
    // An event stream never ends, so read no body.
    request(&url, &[], None, Duration::from_secs(2), 0).is_ok()
}

fn count(value: Option<&Value>) -> Option<u64> {
    value?.as_u64()
}

/// The daemon host and port from `[daemon]` in config.toml, without full validation.
pub fn configured_endpoint() -> (String, u16) {
    let daemon = std::fs::read_to_string(refract_home().join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Table>(&text).ok())
        .and_then(|mut table| table.remove("daemon"));
    let daemon = daemon.as_ref().and_then(toml::Value::as_table);
    let host = daemon
        .and_then(|table| table.get("host"))
        .and_then(toml::Value::as_str)
        .filter(|host| !host.is_empty())
        .unwrap_or("127.0.0.1");
    let port = daemon
        .and_then(|table| table.get("port"))
        .and_then(toml::Value::as_integer)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .unwrap_or(DEFAULT_PORT);
    (host.to_owned(), port)
}

/// POST the shutdown request.
pub fn post_shutdown(
    token: &str,
    host: &str,
    port: u16,
    timeout: Duration,
    force: bool,
) -> Shutdown {
    let url = format!(
        "http://{}/dashboard/api/shutdown",
        netloc(&connect_host(host), port)
    );
    let bearer = format!("Bearer {token}");
    let mut headers = vec![("Authorization", bearer.as_str())];
    if force {
        headers.push(("Content-Type", "application/json"));
    }
    let body: &[u8] = if force { br#"{"force": true}"# } else { b"" };
    match request(&url, &headers, Some(body), timeout, MAX_REPLY_BYTES) {
        Ok(reply) if reply.is_success() => Shutdown::Reply(reply.body),
        Ok(reply) => Shutdown::Failed(ShutdownFailure::Http(reply.status)),
        Err(TransportError::Refused) => Shutdown::Gone,
        Err(TransportError::Timeout) => Shutdown::Failed(ShutdownFailure::Timeout),
        Err(TransportError::Other) => Shutdown::Failed(ShutdownFailure::Unreachable),
    }
}

/// POST a JSON body to a loopback route with the daemon token.
pub fn post_json(
    token: &str,
    host: &str,
    port: u16,
    path: &str,
    payload: &Value,
    timeout: Duration,
) -> Result<Vec<u8>, ShutdownFailure> {
    let url = format!("http://{}{path}", netloc(&connect_host(host), port));
    let bearer = format!("Bearer {token}");
    let headers = [
        ("Authorization", bearer.as_str()),
        ("Content-Type", "application/json"),
    ];
    let body = payload.to_string();
    match request(
        &url,
        &headers,
        Some(body.as_bytes()),
        timeout,
        MAX_REPLY_BYTES,
    ) {
        Ok(reply) if reply.is_success() => Ok(reply.body),
        Ok(reply) => Err(ShutdownFailure::Http(reply.status)),
        Err(TransportError::Timeout) => Err(ShutdownFailure::Timeout),
        Err(_) => Err(ShutdownFailure::Unreachable),
    }
}

/// (stopping, running, queued) from the shutdown reply, or None when it is unreadable.
pub fn shutdown_reply(raw: &[u8]) -> Option<(bool, u64, u64)> {
    let reply: Value = serde_json::from_slice(raw).ok()?;
    Some((
        reply.get("stopping")?.as_bool()?,
        count(reply.get("running"))?,
        count(reply.get("queued"))?,
    ))
}

/// Call `done` every `poll` until it is true or `wait` passed.
pub fn poll_until(wait: Duration, poll: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + wait;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
    true
}

/// True once the daemon file is gone and the port is closed.
pub fn wait_for_stop(host: &str, port: u16, wait: Duration) -> bool {
    let daemon_file = refract_home().join(DAEMON_FILE);
    poll_until(wait, POLL, || {
        !daemon_file.exists() && !port_open(host, port)
    })
}

/// True once the daemon answers the probe.
pub fn wait_until_answers(host: &str, port: u16, wait: Duration) -> bool {
    poll_until(wait, POLL, || daemon_answers(host, port))
}

/// Start `refract serve` in the background: the `refract` on PATH, or else this binary.
pub fn spawn_serve() -> io::Result<()> {
    let program =
        refract_agent_cli::platform::which("refract", &refract_agent_cli::platform::process_path())
            .map_or_else(std::env::current_exe, Ok)?;
    let argv = crate::runner::processes::prepare_command(&[program.into(), "serve".into()])?;
    let mut command = std::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::runner::processes::detached_command(&mut command);
    crate::runner::processes::keep_std_handles_private();
    command.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::*;

    /// A server that answers one request with `response` and returns the request text.
    fn serve_once(response: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                seen.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&seen).to_ascii_lowercase();
                let body = text
                    .split("content-length: ")
                    .nth(1)
                    .and_then(|rest| rest.lines().next()?.parse::<usize>().ok())
                    .unwrap_or(0);
                if let Some(head) = text.find("\r\n\r\n")
                    && seen.len() >= head + 4 + body
                {
                    break;
                }
                if read == 0 {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&seen).into_owned()
        });
        (port, handle)
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    const DENIED: &str =
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    #[test]
    fn post_shutdown_sends_the_bearer_and_returns_the_reply() {
        let (port, server) = serve_once(OK);
        let outcome = post_shutdown("tok", "127.0.0.1", port, Duration::from_secs(5), false);
        assert_eq!(outcome, Shutdown::Reply(b"ok".to_vec()));
        let seen = server.join().unwrap();
        assert!(seen.starts_with("POST /dashboard/api/shutdown "), "{seen}");
        assert!(
            seen.to_ascii_lowercase()
                .contains("authorization: bearer tok")
        );
        assert!(
            !seen.to_ascii_lowercase().contains("content-type"),
            "{seen}"
        );
    }

    #[test]
    fn post_shutdown_force_sends_a_json_body() {
        let (port, server) = serve_once(OK);
        post_shutdown("tok", "0.0.0.0", port, Duration::from_secs(5), true);
        let seen = server.join().unwrap();
        assert!(seen.ends_with(r#"{"force": true}"#), "{seen}");
        assert!(
            seen.to_ascii_lowercase()
                .contains("content-type: application/json")
        );
    }

    #[test]
    fn a_failed_request_reports_its_kind() {
        let (port, server) = serve_once(DENIED);
        let outcome = post_shutdown("t", "127.0.0.1", port, Duration::from_secs(5), false);
        assert_eq!(outcome, Shutdown::Failed(ShutdownFailure::Http(401)));
        server.join().unwrap();

        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let outcome = post_shutdown("t", "127.0.0.1", port, Duration::from_secs(5), false);
        assert_eq!(outcome, Shutdown::Gone);
        assert!(!port_open("127.0.0.1", port));
        assert!(!daemon_answers("127.0.0.1", port));

        // A listener that never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let outcome = post_shutdown("t", "127.0.0.1", port, Duration::from_millis(300), false);
        assert_eq!(outcome, Shutdown::Failed(ShutdownFailure::Timeout));
    }

    #[test]
    fn any_http_status_counts_as_an_answer() {
        let (port, server) = serve_once(DENIED);
        assert!(daemon_answers("127.0.0.1", port));
        server.join().unwrap();
    }

    #[test]
    fn the_shutdown_reply_needs_a_flag_and_two_counts() {
        let reply = br#"{"stopping": false, "running": 2, "queued": 3}"#;
        assert_eq!(shutdown_reply(reply), Some((false, 2, 3)));
        for raw in [
            "not json",
            "[]",
            r#"{"running": 0, "queued": 0}"#,
            r#"{"stopping": 1, "running": 0, "queued": 0}"#,
            r#"{"stopping": true, "running": -1, "queued": 0}"#,
            r#"{"stopping": true, "running": true, "queued": 0}"#,
            r#"{"stopping": true, "running": 0}"#,
        ] {
            assert_eq!(shutdown_reply(raw.as_bytes()), None, "{raw}");
        }
    }

    #[test]
    fn netloc_brackets_an_ipv6_host() {
        assert_eq!(netloc("localhost", 80), "localhost:80");
        assert_eq!(netloc("::1", 80), "[::1]:80");
        assert_eq!(netloc("[::1]", 80), "[::1]:80");
    }

    #[test]
    fn poll_until_stops_at_the_deadline() {
        let mut answers = [false, false, true].into_iter();
        let poll = Duration::from_millis(1);
        assert!(poll_until(Duration::from_secs(5), poll, || answers
            .next()
            .unwrap()));
        assert!(!poll_until(Duration::from_millis(20), poll, || false));
    }
}
