//! Port of `server/src/refract/watch.py`: print one line for each job event and coordinator mention of the current
//! project.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::api::mcp::app::is_loopback_bind;
use crate::daemon_control::{self, DaemonFile, netloc};
use crate::runner::projects::{project_root, resolve_path};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REPLY: u64 = 64 * 1024 * 1024;
const FIRST_DELAY: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(10);

static NOT_PRINTABLE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[[\p{C}\p{Z}]--[ ]]").ok());

fn is_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn comparable(path: &Path) -> String {
    let text = resolve_path(path).to_string_lossy().into_owned();
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The line of a terminal job or a pending question of this project, once for each.
fn job_line(
    job_id: &str,
    job: &Value,
    project: &Path,
    seen: &mut HashSet<(String, String)>,
) -> Option<String> {
    let agent = job.get("agent")?.as_str()?;
    let state = job.get("state")?.as_str()?;
    if ![job_id, agent, state].iter().all(|value| is_safe(value)) {
        return None;
    }
    let root = job
        .get("project_root")?
        .as_str()
        .filter(|root| !root.is_empty())?;
    if comparable(Path::new(root)) != comparable(project) {
        return None;
    }
    let terminal = matches!(state, "succeeded" | "failed" | "cancelled" | "interrupted");
    let question = job.get("pending_question").unwrap_or(&Value::Null);
    if !terminal && !truthy(question) {
        return None;
    }
    // A pending question has its own key, so each question of a running job reports once.
    let key = match question.get("question_id").filter(|id| !id.is_null()) {
        Some(id) if !terminal => format!("question:{id}"),
        _ => state.to_owned(),
    };
    seen.insert((job_id.to_owned(), key)).then(|| {
        format!(
            "refract job {job_id} {agent} {state}: call wait(job_ids=[\"{job_id}\"], timeout_s=0)"
        )
    })
}

fn mention_line(post: &Value) -> Option<String> {
    let slug = post.get("board")?.as_str().filter(|slug| is_safe(slug))?;
    let author = post
        .get("author")?
        .as_str()
        .filter(|author| !author.is_empty() && is_safe(&author.replace(':', "_")))?;
    let id = post.get("id")?.as_i64()?;
    let phase = match post.get("phase") {
        None | Some(Value::Null) => "-".to_owned(),
        Some(phase) => phase.as_i64()?.to_string(),
    };
    let head = post.get("head")?.as_str()?;
    let printable = NOT_PRINTABLE
        .as_ref()
        .map_or_else(|| head.into(), |pattern| pattern.replace_all(head, ""));
    let text: String = printable.chars().take(120).collect();
    Some(format!(
        "board {slug} post {id} phase {phase} from {author} mentions coordinator: {text}"
    ))
}

fn quote(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// One daemon, as `daemon.json` describes it.
struct Client {
    base: String,
    bearer: String,
}

impl Client {
    fn get_json(&self, path: &str) -> Option<Result<Value, ()>> {
        let reply = daemon_control::request(
            &format!("{}{path}", self.base),
            &[("Authorization", &self.bearer)],
            None,
            TIMEOUT,
            MAX_REPLY,
        )
        .ok()?;
        if reply.status != 200 {
            return Some(Err(()));
        }
        Some(serde_json::from_slice(&reply.body).map_err(drop))
    }

    /// The event stream, when the daemon answers 200. It has no time limit between events.
    fn events(&self) -> Option<impl Read + use<>> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .timeout_connect(Some(TIMEOUT))
            .timeout_recv_response(Some(TIMEOUT))
            .build()
            .into();
        let response = agent
            .get(format!("{}/dashboard/api/events", self.base))
            .header("Authorization", &self.bearer)
            .call()
            .ok()?;
        (response.status().as_u16() == 200).then(|| response.into_body().into_reader())
    }

    /// Mention lines for posts above `after`, and the new cursor. With no cursor, only the newest post ID. None means
    /// that the connection failed.
    fn mentions(&self, project: &Path, after: Option<i64>) -> Option<(Vec<String>, Option<i64>)> {
        let mut query = format!(
            "root={}&target=role%3Acoordinator",
            quote(&project.to_string_lossy())
        );
        if let Some(after) = after {
            query.push_str(&format!("&after={after}"));
        }
        let Ok(data) = self.get_json(&format!("/dashboard/api/mentions?{query}"))? else {
            return Some((Vec::new(), after));
        };
        if !data.is_object() {
            return Some((Vec::new(), after));
        }
        let Some(mut cursor) = after else {
            return Some((Vec::new(), data.get("newest").and_then(Value::as_i64)));
        };
        let mut lines = Vec::new();
        for post in data
            .get("posts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(line) = mention_line(post) {
                lines.push(line);
                cursor = cursor.max(post["id"].as_i64().unwrap_or(cursor));
            }
        }
        Some((lines, Some(cursor)))
    }
}

fn print(out: &mut impl Write, lines: &[String]) {
    for line in lines {
        // A closed pipe must not end the monitor with a panic.
        let _ = writeln!(out, "{line}");
    }
    let _ = out.flush();
}

struct Monitor<W> {
    project: PathBuf,
    out: W,
    seen: HashSet<(String, String)>,
    cursor: Option<i64>,
}

impl<W: Write> Monitor<W> {
    /// Read one event stream to its end. True when the stream opened.
    fn connection(&mut self, daemon: &DaemonFile) -> bool {
        if !is_loopback_bind(&daemon.host) {
            return false;
        }
        let host = daemon.host.trim_matches(['[', ']']);
        let client = Client {
            base: format!("http://{}", netloc(host, daemon.port)),
            bearer: format!("Bearer {}", daemon.token),
        };
        let Some(stream) = client.events() else {
            return false;
        };
        let first = self.cursor.is_none();
        let Some((lines, cursor)) = client.mentions(&self.project, self.cursor) else {
            return true;
        };
        self.cursor = cursor;
        if !first {
            print(&mut self.out, &lines);
        }
        let mut reader = BufReader::new(stream);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => return true,
                Ok(_) => {}
            }
            if let Some(data) = raw.strip_prefix(b"data:") {
                self.event(&client, data);
            }
        }
    }

    fn event(&mut self, client: &Client, data: &[u8]) {
        let Ok(event) = serde_json::from_slice::<Value>(data) else {
            return;
        };
        if event.get("kind").and_then(Value::as_str) == Some("board") {
            if let Some((lines, cursor)) = client.mentions(&self.project, self.cursor) {
                self.cursor = cursor;
                print(&mut self.out, &lines);
            }
            return;
        }
        let Some(job_id) = event
            .get("job_id")
            .and_then(Value::as_str)
            .filter(|id| is_safe(id))
        else {
            return;
        };
        let Some(Ok(job)) = client.get_json(&format!("/dashboard/api/jobs/{job_id}")) else {
            return;
        };
        if let Some(line) = job_line(job_id, &job, &self.project, &mut self.seen) {
            print(&mut self.out, &[line]);
        }
    }
}

/// Follow the daemon until `sleep` returns false.
fn follow(
    project: PathBuf,
    out: impl Write,
    daemon: impl Fn() -> Option<DaemonFile>,
    mut sleep: impl FnMut(Duration) -> bool,
) {
    let mut monitor = Monitor {
        project,
        out,
        seen: HashSet::new(),
        cursor: None,
    };
    let mut delay = FIRST_DELAY;
    loop {
        if let Some(found) = daemon()
            && monitor.connection(&found)
        {
            delay = FIRST_DELAY;
        }
        if !sleep(delay) {
            return;
        }
        delay = (delay * 2).min(MAX_DELAY);
    }
}

/// The project to watch, or None when the session must stay silent.
fn target(path: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name| env(name).is_some_and(|value: String| !value.is_empty());
    if set("REFRACT_DISABLE") || set("REFRACT_JOB_ID") {
        return None;
    }
    let path = match path.filter(|path| !path.is_empty()) {
        Some(path) => path.to_owned(),
        None => std::env::current_dir().ok()?.to_string_lossy().into_owned(),
    };
    project_root(&path).ok()
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Run `refract watch` until a signal arrives. It returns the exit code, which is always 0.
pub fn watch(path: Option<&str>) -> u8 {
    let Some(project) = target(path, |name| std::env::var(name).ok()) else {
        return 0;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 0;
    };
    // The monitor blocks on the event stream, so it runs on its own thread. The process exit ends the thread.
    std::thread::spawn(move || {
        follow(
            project,
            std::io::stdout(),
            daemon_control::read_daemon_file,
            |delay| {
                std::thread::sleep(delay);
                true
            },
        );
    });
    runtime.block_on(stop_signal());
    0
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;

    /// A server that answers each request with `reply(path)` and records the request heads.
    fn server(
        mut reply: impl FnMut(&str) -> (u16, String) + Send + 'static,
    ) -> (DaemonFile, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                record.lock().unwrap().push(head);
                let (status, body) = reply(&path);
                let text = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(text.as_bytes());
            }
        });
        let daemon = DaemonFile {
            token: "private-token".into(),
            host: "127.0.0.1".into(),
            port,
            pid: None,
        };
        (daemon, seen)
    }

    /// Follow `daemon` for `rounds` connections. It returns the output and the delays.
    fn run(project: &Path, daemon: &DaemonFile, rounds: usize) -> (String, Vec<f64>) {
        let mut out = Vec::new();
        let mut delays = Vec::new();
        follow(
            project.to_path_buf(),
            &mut out,
            || Some(daemon.clone()),
            |delay| {
                delays.push(delay.as_secs_f64());
                delays.len() < rounds
            },
        );
        (String::from_utf8(out).unwrap(), delays)
    }

    fn job(root: &Path, state: &str, question: Value) -> Value {
        json!({"project_root": root.to_string_lossy(), "agent": "builder", "state": state,
               "pending_question": question, "result": "private-result"})
    }

    const WAIT: &str = "call wait(job_ids=[\"job-1\"], timeout_s=0)";

    #[test]
    fn job_events_filter_and_report_each_question_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut seen = HashSet::new();
        let mut line = |id: &str, value: Value| job_line(id, &value, root, &mut seen);
        let done = job(root, "succeeded", Value::Null);
        assert_eq!(
            line("job-1", done.clone()),
            Some(format!("refract job job-1 builder succeeded: {WAIT}"))
        );
        assert_eq!(line("job-1", done), None);
        assert_eq!(
            line("job-2", job(&root.join("other"), "succeeded", Value::Null)),
            None
        );
        assert_eq!(line("job-1", job(root, "running", Value::Null)), None);
        let first = job(
            root,
            "running",
            json!({"question_id": "1", "text": "secret"}),
        );
        let second = job(
            root,
            "running",
            json!({"question_id": "2", "text": "other"}),
        );
        let running = Some(format!("refract job job-1 builder running: {WAIT}"));
        assert_eq!(line("job-1", first.clone()), running);
        assert_eq!(line("job-1", first), None);
        assert_eq!(line("job-1", second), running);
        assert!(line("job-1", job(root, "failed", Value::Null)).is_some());
        let mut hostile = job(root, "failed", Value::Null);
        hostile["agent"] = json!("agent\nsecret");
        assert_eq!(line("job-3", hostile), None);
        assert_eq!(line("job-4\"", job(root, "failed", Value::Null)), None);
    }

    #[test]
    fn mention_lines_reject_untrusted_fields() {
        let post = json!({"board": "wave", "id": 1, "phase": null, "author": "coordinator", "head": "x".repeat(200)});
        assert_eq!(
            mention_line(&post),
            Some(format!(
                "board wave post 1 phase - from coordinator mentions coordinator: {}",
                "x".repeat(120)
            ))
        );
        for (key, value) in [
            ("board", json!("wave\nx")),
            ("author", json!("job 1")),
            ("id", json!("1")),
            ("phase", json!("2")),
        ] {
            let mut bad = post.clone();
            bad[key] = value;
            assert_eq!(mention_line(&bad), None, "{key}");
        }
        assert_eq!(mention_line(&json!([])), None);
    }

    #[test]
    fn the_stream_reports_a_job_once_without_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let detail = job(dir.path(), "failed", Value::Null).to_string();
        let (daemon, seen) = server(move |path| {
            if path == "/dashboard/api/events" {
                let event = "data: {\"job_id\": \"job-1\", \"kind\": \"changed\"}\n";
                (200, format!(": connected\n{event}{event}"))
            } else if path.starts_with("/dashboard/api/mentions") {
                (200, json!({"posts": [], "newest": 0}).to_string())
            } else {
                (200, detail.clone())
            }
        });
        let (out, delays) = run(dir.path(), &daemon, 3);
        assert_eq!(out, format!("refract job job-1 builder failed: {WAIT}\n"));
        assert_eq!(delays, [0.5, 0.5, 0.5]);
        assert!(seen.lock().unwrap().iter().all(|head| {
            head.to_ascii_lowercase()
                .contains("authorization: bearer private-token")
        }));
    }

    #[test]
    fn the_backoff_resets_after_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut statuses = [503, 503, 200, 404, 503].into_iter();
        let (daemon, _) = server(move |path| {
            if path == "/dashboard/api/events" {
                (statuses.next().unwrap_or(503), String::new())
            } else {
                (404, String::new())
            }
        });
        assert_eq!(run(dir.path(), &daemon, 4).1, [0.5, 1.0, 0.5, 1.0]);
    }

    #[test]
    fn a_board_event_prints_each_new_mention_after_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mention = json!({"board": "wave", "id": 5, "phase": 2, "author": "job:job-1",
                             "head": "Need review\u{1b}[31m now"});
        let mut replies = [
            json!({"posts": [], "newest": 4}),
            json!({"posts": [mention], "newest": 5}),
            json!({"posts": [], "newest": 5}),
        ]
        .into_iter();
        let (daemon, seen) = server(move |path| {
            if path == "/dashboard/api/events" {
                let event = "data: {\"job_id\": \"\", \"kind\": \"board\"}\n";
                (200, format!("{event}{event}"))
            } else {
                (200, replies.next().unwrap().to_string())
            }
        });
        let (out, _) = run(dir.path(), &daemon, 1);
        assert_eq!(
            out,
            "board wave post 5 phase 2 from job:job-1 mentions coordinator: Need review[31m now\n"
        );
        let paths: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|head| head.split(' ').nth(1).map(str::to_owned))
            .filter(|path| path.starts_with("/dashboard/api/mentions"))
            .collect();
        assert_eq!(paths.len(), 3);
        assert!(!paths[0].contains("after"));
        assert!(paths[0].contains("target=role%3Acoordinator"));
        assert!(paths[1].ends_with("&after=4"));
        assert!(paths[2].ends_with("&after=5"));
    }

    #[test]
    fn a_disabled_or_worker_session_and_a_missing_path_stay_silent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        for name in ["REFRACT_DISABLE", "REFRACT_JOB_ID"] {
            let env = |asked: &str| (asked == name).then(|| "1".to_owned());
            assert_eq!(target(Some(&path), env), None, "{name}");
        }
        let missing = dir.path().join("missing");
        assert_eq!(target(Some(&missing.to_string_lossy()), |_| None), None);
        // A directory outside Git is its own project.
        assert_eq!(
            target(Some(&path), |_| None).map(|found| comparable(&found)),
            Some(comparable(dir.path()))
        );
    }
}
