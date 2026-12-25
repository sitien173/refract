//! Port of `server/src/refract/channel.py`: the stdio MCP channel for session replies.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rmcp::ErrorData as McpError;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomNotification,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    ServerNotification, Tool,
};
use rmcp::service::{NotificationContext, Peer, RequestContext, RoleServer};
use rmcp::{ServerHandler, ServiceExt};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use crate::api::mcp::app::is_loopback_bind;
use crate::config::refract_home;
use crate::daemon_control::{self, netloc};

const NAME: &str = "refract-channel";
const INSTRUCTIONS: &str = "Events arrive as <channel source=\"refract-channel\" ...>. Use reply to send a message to the dashboard and Telegram.";
const POST_TIMEOUT: Duration = Duration::from_secs(35);
const MAX_REPLY: u64 = 16 * 1024 * 1024;
const RETRY_DELAY: Duration = Duration::from_secs(1);
const PERMISSION_REQUEST: &str = "notifications/claude/channel/permission_request";

/// A request to the daemon did not give a JSON object.
#[derive(Debug, PartialEq, Eq)]
struct Unavailable;

type Post = Arc<dyn Fn(&str, &Value) -> Result<Map<String, Value>, Unavailable> + Send + Sync>;

/// Send `body` to the daemon that `data`, the content of daemon.json, names.
fn post_to(data: &Value, path: &str, body: &Value) -> Result<Map<String, Value>, Unavailable> {
    let host = data["host"].as_str().filter(|host| is_loopback_bind(host));
    let port = data["port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok());
    let token = data["ask_token"].as_str().filter(|token| !token.is_empty());
    let (Some(host), Some(port @ 1..), Some(token)) = (host, port, token) else {
        return Err(Unavailable);
    };
    let reply = daemon_control::request(
        &format!(
            "http://{}{path}",
            netloc(host.trim_matches(['[', ']']), port)
        ),
        &[
            ("Authorization", &format!("Bearer {token}")),
            ("Content-Type", "application/json"),
        ],
        Some(body.to_string().as_bytes()),
        POST_TIMEOUT,
        MAX_REPLY,
    )
    .map_err(|_| Unavailable)?;
    match serde_json::from_slice(&reply.body) {
        Ok(Value::Object(map)) if reply.is_success() => Ok(map),
        _ => Err(Unavailable),
    }
}

fn post(path: &str, body: &Value) -> Result<Map<String, Value>, Unavailable> {
    let text = std::fs::read_to_string(refract_home().join(daemon_control::DAEMON_FILE));
    let data = serde_json::from_str(&text.map_err(|_| Unavailable)?).map_err(|_| Unavailable)?;
    post_to(&data, path, body)
}

/// The permission requests of this session.
#[derive(Default)]
struct Permissions {
    /// The ask ID of each open request. It is None while the daemon creates the ask.
    pending: HashMap<String, Option<String>>,
    used: HashSet<String>,
}

struct Channel {
    session_id: String,
    enabled: bool,
    cwd: String,
    post: Post,
    permissions: Mutex<Permissions>,
    poller: Mutex<Option<JoinHandle<()>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(text: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text)])
}

impl Channel {
    fn active(&self) -> bool {
        self.enabled && !self.session_id.is_empty()
    }

    async fn send(
        &self,
        path: &'static str,
        body: Value,
    ) -> Result<Map<String, Value>, Unavailable> {
        let post = self.post.clone();
        tokio::task::spawn_blocking(move || post(path, &body))
            .await
            .unwrap_or(Err(Unavailable))
    }

    /// Forward the answers of the daemon until the task ends.
    async fn poll(&self, peer: Peer<RoleServer>) {
        loop {
            let body = json!({"session_id": self.session_id});
            let complete = match self.send("/session-ask/channel", body).await {
                Ok(result) => self.forward(&peer, result.get("items")).await,
                Err(Unavailable) => false,
            };
            if !complete {
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    }

    /// It returns false when an item has a wrong shape or the client is gone.
    async fn forward(&self, peer: &Peer<RoleServer>, items: Option<&Value>) -> bool {
        let items = match items {
            None => return true,
            Some(items) => match items.as_array() {
                Some(items) => items,
                None => return false,
            },
        };
        for item in items.iter().filter_map(Value::as_object) {
            let notification = if item.contains_key("behavior") {
                match self.verdict(item).await {
                    Some(params) => CustomNotification::new(
                        "notifications/claude/channel/permission",
                        Some(params),
                    ),
                    None => continue,
                }
            } else {
                let (Some(reply), Some(source), Some(ask_id)) =
                    (item.get("reply"), item.get("source"), item.get("ask_id"))
                else {
                    return false;
                };
                let params =
                    json!({"content": reply, "meta": {"source": source, "ask_id": ask_id}});
                CustomNotification::new("notifications/claude/channel", Some(params))
            };
            let notification = ServerNotification::CustomNotification(notification);
            if peer.send_notification(notification).await.is_err() {
                return false;
            }
        }
        true
    }

    /// The verdict of an open request of this session. Each request takes one verdict.
    async fn verdict(&self, item: &Map<String, Value>) -> Option<Value> {
        let request_id = item.get("request_id")?.as_str()?;
        let behavior = item.get("behavior")?.as_str()?;
        while locked(&self.permissions).pending.get(request_id) == Some(&None) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut permissions = locked(&self.permissions);
        let ask_id = permissions.pending.get(request_id)?.as_deref();
        if ask_id != item.get("ask_id")?.as_str() || !matches!(behavior, "allow" | "deny") {
            return None;
        }
        permissions.pending.remove(request_id);
        permissions.used.insert(request_id.to_owned());
        Some(json!({"request_id": request_id, "behavior": behavior}))
    }

    async fn request_permission(&self, params: &Value) {
        let field = |name: &str| params[name].as_str();
        let (Some(request_id), Some(tool_name), Some(description), Some(input_preview)) = (
            field("request_id"),
            field("tool_name"),
            field("description"),
            field("input_preview"),
        ) else {
            return;
        };
        if !self.active() || request_id.is_empty() {
            return;
        }
        {
            let mut permissions = locked(&self.permissions);
            if permissions.pending.contains_key(request_id) || permissions.used.contains(request_id)
            {
                return;
            }
            permissions.pending.insert(request_id.to_owned(), None);
        }
        let body = json!({
            "kind": "permission", "session_id": self.session_id, "cwd": self.cwd, "channel": true,
            "request_id": request_id, "tool_name": tool_name, "description": description,
            "input_preview": input_preview,
        });
        let created = self.send("/session-ask", body).await.ok();
        let ask_id = created
            .and_then(|created| Some(created.get("id")?.as_str()?.to_owned()))
            .filter(|id| !id.is_empty());
        let mut permissions = locked(&self.permissions);
        match ask_id {
            Some(id) => permissions.pending.insert(request_id.to_owned(), Some(id)),
            None => permissions.pending.remove(request_id),
        };
    }
}

/// The MCP handler of one channel.
#[derive(Clone)]
struct Server(Arc<Channel>);

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        let mut experimental = std::collections::BTreeMap::new();
        experimental.insert("claude/channel".to_owned(), Map::new());
        if self.0.active() {
            experimental.insert("claude/channel/permission".to_owned(), Map::new());
        }
        capabilities.experimental = Some(experimental);
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(NAME, crate::VERSION))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let reply = json!({
            "name": "reply",
            "description": "Send a message to the dashboard and Telegram.",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
        });
        let tools: Vec<Tool> = if self.0.active() {
            serde_json::from_value(reply).into_iter().collect()
        } else {
            Vec::new()
        };
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let channel = &self.0;
        if channel.session_id.is_empty() {
            return Ok(failed("Unknown session").into());
        }
        let text = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("text")?.as_str())
            .filter(|text| !text.trim().is_empty());
        let Some(text) = text.filter(|_| channel.enabled && request.name == "reply") else {
            return Ok(failed("Channel unavailable or invalid text").into());
        };
        let body = json!({
            "kind": "reply", "session_id": channel.session_id, "cwd": channel.cwd, "message": text,
            "channel": true,
        });
        if channel.send("/session-ask", body).await.is_err() {
            return Ok(failed("Daemon unavailable").into());
        }
        let mut result = CallToolResult::success(vec![ContentBlock::text(r#"{"ok":true}"#)]);
        result.structured_content = Some(json!({"ok": true}));
        Ok(result.into())
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if !self.0.active() {
            return;
        }
        let mut poller = locked(&self.0.poller);
        if poller.is_none() {
            let channel = self.0.clone();
            *poller = Some(tokio::spawn(
                async move { channel.poll(context.peer).await },
            ));
        }
    }

    async fn on_custom_notification(
        &self,
        notification: CustomNotification,
        _context: NotificationContext<RoleServer>,
    ) {
        if notification.method == PERMISSION_REQUEST
            && let Some(params) = &notification.params
        {
            self.0.request_permission(params).await;
        }
    }
}

/// Serve the channel until the client closes the transport.
async fn run<R, W>(channel: Channel, transport: (R, W)) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let channel = Arc::new(channel);
    let served = match Server(channel.clone()).serve(transport).await {
        Ok(service) => service
            .waiting()
            .await
            .map(drop)
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    if let Some(poller) = locked(&channel.poller).take() {
        poller.abort();
    }
    served
}

/// The channel of the session that `env` names.
fn from_env(env: impl Fn(&str) -> Option<String>, post: Post) -> Channel {
    Channel {
        session_id: env("CLAUDE_CODE_SESSION_ID")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        enabled: env("CLAUDE_PLUGIN_OPTION_RELAY_MODE").as_deref() == Some("channel"),
        cwd: std::env::current_dir()
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .unwrap_or_default(),
        post,
        permissions: Mutex::default(),
        poller: Mutex::default(),
    }
}

/// Run `refract channel` on stdin and stdout. It returns the exit code.
pub fn channel() -> u8 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Cannot start the async runtime: {error}");
            return 1;
        }
    };
    let channel = from_env(|name| std::env::var(name).ok(), Arc::new(post));
    let served = runtime.block_on(run(channel, rmcp::transport::stdio()));
    // An open poll of the daemon must not hold the process until its timeout.
    runtime.shutdown_background();
    match served {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::mpsc;

    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    use super::*;

    /// An MCP client that speaks JSON lines over memory pipes.
    struct Client {
        input: WriteHalf<DuplexStream>,
        output: Lines<BufReader<ReadHalf<DuplexStream>>>,
        info: Value,
        server: JoinHandle<Result<(), String>>,
    }

    impl Client {
        async fn start(session: Option<&str>, mode: Option<&str>, post: Post) -> Self {
            let (near, far) = tokio::io::duplex(64 * 1024);
            let env = |name: &str| match name {
                "CLAUDE_CODE_SESSION_ID" => session.map(str::to_owned),
                _ => mode.map(str::to_owned),
            };
            let server = tokio::spawn(run(from_env(env, post), tokio::io::split(far)));
            let (output, input) = tokio::io::split(near);
            let mut client = Self {
                input,
                output: BufReader::new(output).lines(),
                info: Value::Null,
                server,
            };
            let params = json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            });
            client.info = client.request("initialize", params).await;
            client.notify("notifications/initialized", json!({})).await;
            client
        }

        async fn write(&mut self, message: Value) {
            self.input
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.write(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn read(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(5), self.output.next_line()).await;
            serde_json::from_str(&line.expect("a message in time").unwrap().unwrap()).unwrap()
        }

        /// The result of a request. No notification may arrive first.
        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.write(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
                .await;
            let reply = self.read().await;
            assert_eq!(reply["id"], 1, "{reply}");
            reply["result"].clone()
        }

        async fn reply(&mut self, arguments: Value) -> Value {
            self.request(
                "tools/call",
                json!({"name": "reply", "arguments": arguments}),
            )
            .await
        }

        async fn silent(&mut self) {
            let line =
                tokio::time::timeout(Duration::from_millis(150), self.output.next_line()).await;
            assert!(line.is_err(), "{line:?}");
        }
    }

    type Requests = Arc<Mutex<Vec<(String, Value)>>>;

    /// A daemon that gives each queued poll reply once and records the created asks.
    fn daemon() -> (Post, mpsc::Sender<Value>, Requests) {
        let (answers, queue) = mpsc::channel::<Value>();
        let queue = Mutex::new(queue);
        let requests: Requests = Arc::default();
        let seen = requests.clone();
        let post: Post = Arc::new(move |path, body| {
            let reply = if path == "/session-ask/channel" {
                let next = queue
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(20));
                next.unwrap_or_else(|_| json!({"items": []}))
            } else {
                seen.lock().unwrap().push((path.to_owned(), body.clone()));
                json!({"id": "ask-1"})
            };
            Ok(reply.as_object().unwrap().clone())
        });
        (post, answers, requests)
    }

    fn permission_request() -> Value {
        json!({"request_id": "req-1", "tool_name": "Bash", "description": "Run", "input_preview": "ls"})
    }

    #[tokio::test]
    async fn the_channel_delivers_an_answer_and_sends_a_reply() {
        let (post, answers, requests) = daemon();
        let mut client = Client::start(Some(" session-a "), Some("channel"), post).await;
        assert_eq!(client.info["serverInfo"]["name"], "refract-channel");
        assert_eq!(client.info["instructions"], INSTRUCTIONS);
        assert_eq!(
            client.info["capabilities"]["experimental"],
            json!({"claude/channel": {}, "claude/channel/permission": {}})
        );
        let tools = client.request("tools/list", json!({})).await;
        assert_eq!(
            tools["tools"],
            json!([{
                "name": "reply", "description": "Send a message to the dashboard and Telegram.",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
            }])
        );
        answers
            .send(json!({"items": [{"ask_id": "ask-1", "reply": "hello", "source": "telegram"}]}))
            .unwrap();
        let event = client.read().await;
        assert_eq!(event["method"], "notifications/claude/channel");
        assert_eq!(
            event["params"],
            json!({"content": "hello", "meta": {"source": "telegram", "ask_id": "ask-1"}})
        );
        let result = client.reply(json!({"text": "outbound"})).await;
        assert_eq!(result["structuredContent"], json!({"ok": true}));
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let body = json!({"kind": "reply", "session_id": "session-a", "cwd": cwd, "message": "outbound", "channel": true});
        assert_eq!(
            *requests.lock().unwrap(),
            [("/session-ask".to_owned(), body)]
        );
        let blank = client.reply(json!({"text": "  "})).await;
        assert_eq!(
            (&blank["isError"], &blank["content"][0]["text"]),
            (&json!(true), &json!("Channel unavailable or invalid text"))
        );
        drop(client.input);
        drop(client.output);
        tokio::time::timeout(Duration::from_secs(5), client.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_permission_takes_one_verdict_for_its_own_ask() {
        let (post, answers, requests) = daemon();
        let mut client = Client::start(Some("session-a"), Some("channel"), post).await;
        for _ in 0..2 {
            client
                .notify(PERMISSION_REQUEST, permission_request())
                .await;
        }
        while requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let items = json!({"items": [
            {"ask_id": "other", "request_id": "unknown", "behavior": "allow"},
            {"ask_id": "other", "request_id": "req-1", "behavior": "allow"},
            {"ask_id": "ask-1", "request_id": "req-1", "behavior": "maybe"},
            {"ask_id": "ask-1", "request_id": "req-1", "behavior": "allow"},
            {"ask_id": "ask-1", "request_id": "req-1", "behavior": "deny"},
        ]});
        answers.send(items).unwrap();
        let event = client.read().await;
        assert_eq!(event["method"], "notifications/claude/channel/permission");
        assert_eq!(
            event["params"],
            json!({"request_id": "req-1", "behavior": "allow"})
        );
        client
            .notify(PERMISSION_REQUEST, permission_request())
            .await;
        client.silent().await;
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let mut expected = permission_request();
        expected["kind"] = json!("permission");
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&requests[0].1[key], value, "{key}");
        }
    }

    #[tokio::test]
    async fn the_channel_stays_idle_without_a_session_or_in_hooks_mode() {
        for (mode, session, error) in [
            (Some("channel"), Some(""), "Unknown session"),
            (Some("channel"), None, "Unknown session"),
            (
                Some("hooks"),
                Some("session-a"),
                "Channel unavailable or invalid text",
            ),
            (
                None,
                Some("session-a"),
                "Channel unavailable or invalid text",
            ),
        ] {
            let post: Post = Arc::new(|path, _| panic!("unexpected request to {path}"));
            let mut client = Client::start(session, mode, post).await;
            assert_eq!(
                client.info["capabilities"]["experimental"],
                json!({"claude/channel": {}})
            );
            assert_eq!(
                client.request("tools/list", json!({})).await["tools"],
                json!([])
            );
            client
                .notify(PERMISSION_REQUEST, permission_request())
                .await;
            let result = client.reply(json!({"text": "outbound"})).await;
            assert_eq!(
                (&result["isError"], &result["content"][0]["text"]),
                (&json!(true), &json!(error))
            );
            client.silent().await;
        }
    }

    #[tokio::test]
    async fn a_stopped_daemon_gives_a_tool_error() {
        let post: Post = Arc::new(|_, _| Err(Unavailable));
        let mut client = Client::start(Some("s"), Some("channel"), post).await;
        let result = client.reply(json!({"text": "x"})).await;
        assert_eq!(
            (&result["isError"], &result["content"][0]["text"]),
            (&json!(true), &json!("Daemon unavailable"))
        );
    }

    #[test]
    fn a_request_goes_only_to_a_loopback_daemon_with_its_ask_token() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for reply in [
                "200 OK\r\nContent-Length: 11",
                "200 OK\r\nContent-Length: 2",
                "401 X\r\nContent-Length: 11",
            ] {
                let mut stream = listener.accept().unwrap().0;
                // Closing the socket with unread data resets the connection.
                let (mut request, mut buffer) = (Vec::new(), [0; 4096]);
                while !request.ends_with(b"}") {
                    let size = stream.read(&mut buffer).unwrap();
                    request.extend_from_slice(&buffer[..size]);
                }
                heads.push(String::from_utf8_lossy(&request).into_owned());
                let body = if reply.ends_with(": 2") {
                    "[]"
                } else {
                    "{\"id\": \"a\"}"
                };
                stream
                    .write_all(
                        format!("HTTP/1.1 {reply}\r\nConnection: close\r\n\r\n{body}").as_bytes(),
                    )
                    .unwrap();
            }
            heads
        });
        let data =
            json!({"host": "127.0.0.1", "port": port, "ask_token": "ask-secret", "token": "main"});
        let created = post_to(&data, "/session-ask", &json!({"kind": "reply"})).unwrap();
        assert_eq!(created["id"], "a");
        for _ in 0..2 {
            assert_eq!(post_to(&data, "/session-ask", &json!({})), Err(Unavailable));
        }
        let heads = server.join().unwrap();
        assert!(heads[0].starts_with("POST /session-ask HTTP/1.1\r\n"));
        assert!(
            heads[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer ask-secret\r\n")
        );
        for (key, value) in [
            ("host", json!("example.com")),
            ("port", json!(0)),
            ("port", json!(true)),
            ("ask_token", json!("")),
        ] {
            let mut bad = data.clone();
            bad[key] = value;
            assert_eq!(
                post_to(&bad, "/session-ask", &json!({})),
                Err(Unavailable),
                "{key}"
            );
        }
    }
}
