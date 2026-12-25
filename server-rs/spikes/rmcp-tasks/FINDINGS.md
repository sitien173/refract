# rmcp capability spike

Plan: `rust-server-port`, phase 3. Reader: Phase 13 (production MCP layer).

## Result

- Crate: `rmcp` **3.17.0**, the newest release that `cargo search rmcp` and cargo resolved on 2026-12-23. Pinned as `=3.17.0`. Features: `server`, `macros`, `transport-streamable-http-server`. Toolchain: cargo 1.100.1, rustc 1.100.1. Also used: axum 0.8.9, tokio 1.55.0.
- **The main question is answered: rmcp can return a task from one `tools/call`.** A `ServerHandler::call_tool` returns `CallToolResponse::Task(CreateTaskResult)`. rmcp 3.17.0 implements the SEP-2663 tasks extension natively: `get_task`, `update_task`, `cancel_task` are trait methods, and `ServerCapabilities::builder().enable_tasks()` advertises `io.modelcontextprotocol/tasks`.
- **No capability is blocking.** Seven capabilities need a workaround. The spike closes five with one axum layer (`compat`), one with the bearer layer, and one with a config value. No capability is a gap.
- Phase 13 needs: the `compat` layer in `src/main.rs` (about 155 lines with its helpers), `with_json_response(true)`, `keep_alive = None`, and the bearer layer that drains the body.

## Verdicts

Verdict values: **supported** (works with rmcp as is or with config only), **workaround** (a named change makes the probe pass), **gap** (no workaround, blocking). Each row cites the probe line name from `probe.py`. A probe line that is "FAIL without the shim" was observed with `SPIKE_COMPAT=off` (run 2 below).

| Capability | Verdict | Evidence |
|---|---|---|
| Task returned from one `tools/call` (`resultType: "task"`, taskId `wait-*`, ttlMs 7200000, pollIntervalMs 10000) | supported | `task-from-tool-call` PASS. Handler returns `CallToolResponse::Task`. rmcp itself answers -32021 if the client did not declare the extension, so the handler checks `context.client_capabilities().is_some_and(\|c\| c.supports_tasks())` first. |
| `tasks/get` (working with statusMessage, then completed with `result`, failed with `error`) | supported | `task-get-lifecycle` and `error-32603` PASS. The spike keeps a poll-evaluated store like `tasks.py`. It does not use `rmcp::task_manager::TaskManager`, which runs a future per task and settles cancel cooperatively. |
| `tasks/update` and `tasks/cancel` acknowledged, cancelled task reports `cancelled` with no result or error | supported | `task-cancel-and-update` PASS. |
| Tool call falls back to a normal result with no tasks capability, with `timeout_s: 0`, or for a finished job | supported | `task-fallbacks-without-capability` PASS. The decision is handler code, as in `WaitTasks.intercept_tool_call`. |
| `tasks/*` without an `Mcp-Name` header | workaround | rmcp answers -32020 `missing required Mcp-Name header`. Python never requires it, and `server/tests/api/test_mcp_tasks.py` sends none. FAIL without the shim, PASS with it (`tasks-without-mcp-name-header`, `error-32602`). Workaround: axum layer sets `Mcp-Name` from `params.taskId`. |
| `tasks/cancel` result carries `taskId` and `status` | workaround | `CancelTaskParams` handler returns `()`, so rmcp sends `{"resultType":"complete"}`. `test_mcp_tasks.py` reads `result.status`. FAIL without the shim (`tasks-cancel-returns-task-fields`). Workaround: the layer merges the task fields into the cancel response. It buffers only that one short response. |
| `tasks/*` without the tasks capability in request `_meta` | workaround | rmcp answers -32021. Python answers -32602 `Unknown task ID`. FAIL without the shim (`tasks-served-without-client-capability`). Workaround: the layer adds the capability to `_meta` before rmcp sees the request. A client that cannot hold a task never sends these calls, so accepting -32021 is also safe. |
| `2026-07-28` handshake: `server/discover`, `mcp.Client` mode auto and mode pinned | supported | `protocol-2026-07-28-discover`, `-client-auto`, `-client-pinned` PASS. |
| `2026-07-28` error ladder: -32020, -32022, -32602, -32601 with HTTP 400, 400, 400, 404 | supported | `protocol-2026-07-28-error-ladder` PASS. Message text differs from Python (see Differences). |
| `server/discover` `supportedVersions` and -32022 `data.supported` list only `2026-07-28` | workaround | rmcp lists all five revisions. FAIL without the shim (`discover-supported-versions-equal-python`). Cosmetic: the Python client falls back correctly either way. Workaround: the layer filters the list to revisions from `2026-07-28`. |
| Handshake-era versions `2024-11-05`, `2025-03-26`, `2025-06-18`, `2025-11-25` (initialize echoes the version, then `tools/list` and `tools/call` over the session) | supported | `protocol-2024-11-05-handshake`, `protocol-2025-03-26-handshake`, `protocol-2025-06-18-handshake`, `protocol-2025-11-25-handshake`, `protocol-legacy-client-handshake` PASS. |
| Unsupported handshake version gets a counter-offer | supported | `protocol-legacy-unsupported-version-counter-offer` PASS: `1999-01-01` gets `2025-11-25`, as in Python. |
| Stateful sessions with SSE responses (`Mcp-Session-Id`, 400 without it, 404 for an unknown id) | supported | `stateful-sessions-sse` PASS with `legacy_session_mode: true`. |
| `DELETE` of a session answers 200 | workaround | rmcp answers 202. The Python client logs `Session termination failed: 202`. FAIL without the shim (`session-delete-returns-200`). Workaround: the layer maps 202 to 200 for DELETE. |
| Idle sessions stay open (Python `session_idle_timeout=None`) | workaround | rmcp closes an idle session after 5 minutes by default. With `SPIKE_KEEP_ALIVE_S=2` the probe fails (run 3: 404 after 4 s). Workaround: `LocalSessionManager.session_config.keep_alive = None`. PASS in run 1. |
| `2026-07-28` request answered as `application/json` with no session id (Python answers JSON unless the handler streams) | supported | Needs `StreamableHttpServerConfig::with_json_response(true)`. With the default (`false`) the first probe run got `text/event-stream` (FAIL, `modern-response-content-type`). The option does not change handshake-era sessions: `stateful-sessions-sse` still PASS. |
| Progress notifications before a tool result (the `wait` heartbeat) | supported | `progress-notifications-during-call` PASS. Three `notifications/progress` arrive before the result as SSE, on a `2025-11-25` session and on a `2026-07-28` request. The handler uses `context.meta.get_progress_token()` and `context.peer.notify_progress`. |
| Bearer-token rejection (401, `WWW-Authenticate: Bearer`, `Cache-Control: no-store`, body `{"error":"Unauthorized"}`) | workaround | rmcp has no bearer check for this. An axum layer in front of the rmcp service does it (`bearer-auth` PASS: no header, wrong token, Basic, empty token, GET, DELETE; lower-case scheme accepted). The layer must read the request body before it answers: a first draft that replied at once got `ConnectionAbortedError` on 26 of 30 POSTs with a 3 MB body and 2 of 30 with a 200 byte body (`bigbody.py` run on Windows). The Python server gave 0 errors. Fixed in the spike, covered by `bearer-auth-unread-body` PASS. |
| Error code -32602 | supported | `error-32602` PASS: `tasks/get` for an unknown id returns code -32602, message `Unknown task ID`. HTTP status is 200 with a JSON body. Python sends 400. The body is identical, and `test_mcp_tasks.py` accepts 200 or 400. A request with a missing `_meta` gets -32602 with HTTP 400 (`protocol-2026-07-28-error-ladder`). |
| Error code -32603 | supported | `error-32603` PASS in two forms: a failed task carries `error.code` -32603 inside `tasks/get`, and a handler `McpError::internal_error` becomes a JSON-RPC -32603 (HTTP 200, as Python's unmapped code). |
| Tool error results with `isError: true` (invalid arguments, unknown job) on `2026-07-28` and all four handshake-era versions | supported | `tool-error-isError` PASS. The spike parses `arguments` by hand in `call_tool` and returns `CallToolResult::error`. The `#[tool]` and `Parameters<T>` macro path was not tested. |
| Cache hints: `tools/list` carries `ttlMs` 300000 and `cacheScope` private on `2026-07-28`, and neither on handshake-era versions | supported | `cache-hints` PASS. `ListToolsResult::with_all_items(..).with_ttl_ms(300_000).with_cache_scope(CacheScope::Private)`. rmcp adds `resultType` and strips the hints for older peers by itself. |

## Evidence

All commands run from `C:/Users/ngosi/workspaces/refract`. Python is `server/.venv/Scripts/python.exe`, run with `-I`. Port numbers are arbitrary. The token `spike-token` is a placeholder.

1. Build, then start the spike server (this is the Done When command, and it passed):
   ```
   cargo build --manifest-path server-rs/spikes/rmcp-tasks/Cargo.toml
   SPIKE_PORT=18765 SPIKE_MCP_TOKEN=spike-token cargo run --manifest-path server-rs/spikes/rmcp-tasks/Cargo.toml
   ```
2. **Run 1, shim on** (29 PASS, 0 FAIL):
   ```
   server/.venv/Scripts/python.exe -I server-rs/spikes/rmcp-tasks/probe.py --url http://127.0.0.1:18765/mcp --token spike-token
   ```
   Output, with details cut at 230 characters:
   ```
   PASS protocol-2026-07-28-discover - supportedVersions=['2026-07-28'] serverInfo={'name': 'refract', 'title': 'Refract job queue', 'version': '0.0.0'}
   PASS protocol-2026-07-28-client-auto - mcp.Client(mode='auto') negotiated 2026-07-28; list_tools, call_tool, isError ok; ttl_ms=300000
   PASS protocol-2026-07-28-client-pinned - mcp.Client(mode='2026-07-28') negotiated 2026-07-28; list_tools, call_tool, isError ok; ttl_ms=300000
   PASS protocol-2026-07-28-error-ladder - -32020 and -32022 and -32602 and -32601 with HTTP 400, 400, 400, 404
   PASS protocol-2024-11-05-handshake - initialize echoed 2024-11-05; tools/list and tools/call ok over session
   PASS protocol-2025-03-26-handshake - initialize echoed 2025-03-26; tools/list and tools/call ok over session
   PASS protocol-2025-06-18-handshake - initialize echoed 2025-06-18; tools/list and tools/call ok over session
   PASS protocol-2025-11-25-handshake - initialize echoed 2025-11-25; tools/list and tools/call ok over session
   PASS protocol-legacy-client-handshake - mcp.Client(mode='legacy') negotiated 2025-11-25; list_tools, call_tool, isError ok; ttl_ms=0
   PASS protocol-legacy-unsupported-version-counter-offer - initialize with 1999-01-01 answers protocolVersion 2025-11-25
   PASS stateful-sessions-sse - initialize and tools/list answer text/event-stream; missing session id 400; unknown session id 404
   PASS session-delete-returns-200 - DELETE 200, then the session id answers 404
   PASS session-idle-timeout-disabled - session still answers tools/list after 4.0s idle
   PASS modern-response-content-type - 2026-07-28 request answered application/json with no Mcp-Session-Id
   PASS discover-supported-versions-equal-python - supportedVersions ['2026-07-28']
   PASS bearer-auth - 401 with WWW-Authenticate Bearer, Cache-Control no-store and {error: Unauthorized} for no header, wrong token, Basic, empty token, GET, DELETE; 200 for a lower-case scheme
   PASS bearer-auth-unread-body - 20 of 20 POSTs with a 3 MB body and no token got a clean 401
   PASS error-32602 - tasks/get unknown id -> code -32602 'Unknown task ID' (HTTP 200 application/json; Python answers 400 application/json)
   PASS error-32603 - failed task carries error.code -32603; handler error is JSON-RPC -32603 (HTTP 200)
   PASS tool-error-isError - invalid arguments and unknown job give result.isError true (not a JSON-RPC error) on 2026-07-28 and ['2024-11-05', '2025-03-26', '2025-06-18', '2025-11-25']
   PASS progress-notifications-during-call - 3 notifications/progress arrive before the result, as SSE, on a 2025-11-25 session and on a 2026-07-28 request
   PASS cache-hints - 2026-07-28 tools/list ttlMs 300000 and cacheScope private; handshake-era lists carry neither
   PASS task-from-tool-call - tools/call wait returns resultType task, taskId wait-5ce8e881..., status working, ttlMs 7200000, pollIntervalMs 10000
   PASS task-get-lifecycle - tasks/get: working with statusMessage, then completed with result {resultType, content, structuredContent, isError false}
   PASS task-cancel-and-update - tasks/update acknowledged; tasks/cancel acknowledged; tasks/get then reports cancelled with no result or error
   PASS tasks-cancel-returns-task-fields - tasks/cancel result carries taskId and status cancelled
   PASS tasks-without-mcp-name-header - tasks/get without an Mcp-Name header is served
   PASS tasks-served-without-client-capability - tasks/get without the tasks capability still answers -32602 Unknown task ID
   PASS task-fallbacks-without-capability - no capability, timeout_s 0 and an already finished job all return a normal complete result, not a task
   ```
3. **Run 2, shim off** (23 PASS, 6 FAIL). Server started with `SPIKE_COMPAT=off SPIKE_PORT=18768 ...`, same probe command with `--url http://127.0.0.1:18768/mcp`. The six FAIL lines are the rows marked workaround above:
   ```
   FAIL session-delete-returns-200 - DELETE -> 202 (Python 200; the mcp client logs a warning for other codes)
   FAIL discover-supported-versions-equal-python - supportedVersions ['2024-11-05', '2025-03-26', '2025-06-18', '2025-11-25', '2026-07-28'], Python lists only ['2026-07-28']
   FAIL error-32602 - 400 {'jsonrpc': '2.0', 'id': 1, 'error': {'code': -32020, 'message': 'missing required Mcp-Name header for `tasks/get`'}}
   FAIL tasks-cancel-returns-task-fields - tasks/cancel result {'resultType': 'complete'} (server/tests/api/test_mcp_tasks.py reads result.status)
   FAIL tasks-without-mcp-name-header - tasks/get without Mcp-Name -> 400 {'jsonrpc': '2.0', 'id': 1, 'error': {'code': -32020, 'message': 'missing required Mcp-Name header for `tasks/get`'}} (the Python server never requires Mcp-...
   FAIL tasks-served-without-client-capability - without the capability -> 400 {'code': -32021, 'message': 'Missing required client capability', 'data': {'requiredCapabilities': {'extensions': {'io.modelcontextprotocol/tasks': {}}...
   ```
4. **Run 3, idle timeout restored.** Server started with `SPIKE_KEEP_ALIVE_S=2 SPIKE_PORT=18767 ...`, probe with `--only session-idle`:
   `FAIL session-idle-timeout-disabled - after 4.0s idle -> 404 (Python session_idle_timeout=None keeps the session)`
5. **Run 4, Python reference** (21 PASS, 0 FAIL, 8 SKIP). The expected values in `probe.py` come from the Python sources, so the probe ran against a Python `mcp` 2.3.0 server built like `app.py`: `MCPServer("refract", ...)` with `middleware=[error_boundary]`, `extensions=[WaitTasks()]`, `cache_hints={"tools/list": CacheHint(ttl_ms=300_000)}`, `streamable_http_app(json_response=False, stateless_http=False, session_idle_timeout=None)` and `_McpBearerAuth`, with a stub `wait` tool and no `Runtime`. The script sat in the user temp directory (`ref_server.py`), not in the repository. Command: `probe.py --url http://127.0.0.1:18766/mcp --token spike-token --target python`. The 8 SKIP lines need the spike fake job table: error-32603, progress-notifications-during-call, task-from-tool-call, task-get-lifecycle, task-cancel-and-update, tasks-cancel-returns-task-fields, tasks-without-mcp-name-header, task-fallbacks-without-capability. Every other line passed, so the probe expects what Python does.

Both spike servers and the reference server were stopped after the runs.

## Differences that remain (accepted, not blocking)

- HTTP status of a handler-origin JSON-RPC error on `2026-07-28`: rmcp 200, Python 400 (-32602). Body is the same. A layer could remap it, but no test needs it.
- Error message text: unknown method gives `nope/nothing` in rmcp and `Method not found` in Python. A missing `_meta` gives `Invalid params: request _meta is missing or has malformed required fields: ...` in rmcp. Codes and HTTP statuses match.
- Server info and capabilities: rmcp defaults to server name `rmcp`. The spike sets `refract`, title, version through `with_server_info`. Python `initialize` capabilities list `prompts` and `resources` with `listChanged: false` and `tools` with `listChanged: false`. The spike lists `tools: {}` and `extensions`. Python advertises the tasks extension in `server/discover` only. rmcp advertises it in `initialize` too, and needs it advertised to serve `tasks/*`. Phase 13 should call `enable_prompts` and `enable_resources` with empty lists if clients rely on `prompts/list` and `resources/list`. This was observed in the exploratory run, not probed.
- `tools/list` schema: the spike passes a hand-written JSON schema through unchanged. Python's pydantic schema has `title` fields and an `outputSchema`. Phase 13 must write each schema by hand to keep the surface identical.
- Unknown tool name: Python 2.3.0 returned an `isError` result with code `internal_error` on all four handshake-era versions in the exploratory run. The spike returns `invalid_request` there. Phase 13 should copy the Python behavior or decide on a change.
- SSE priming: rmcp starts a handshake-era SSE stream with an empty-data event (`id: 0`, `retry: 3000`). The Python `mcp` client handles it (`protocol-legacy-client-handshake` PASS).
- A standalone `GET` with no session: rmcp answers 400 with plain text `Bad Request: Session ID is required`. Python answers 400 with a JSON-RPC error body.
- Host allow-list: rmcp rejects a non-loopback `Host` header with 403 by default (`StreamableHttpServerConfig::allowed_hosts`, checked with `curl -H "Host: example.com"`). Phase 13 must set `with_allowed_hosts` or `disable_allowed_hosts` for `remote_access` mode.

## Not probed

- `Mcp-Param-*` header validation (SEP-2243), resumable SSE streams, the standalone `GET` stream, `max_sessions` (Python 503), and the request body limit (Python 413 above 4 MiB; the spike layer uses the same 4 MiB for its own buffering).
- Credential isolation between sessions.
- Real `Runtime` and database wiring. The spike uses a fake job table selected by job ID prefix (`ready-`, `slow-`, `fail-`, `crash-`, `heartbeat-`).
- Runs 1, 2 and 4 used the final `probe.py`. Run 3 used the version before the `bearer-auth-unread-body` line was added. That line does not affect the idle check.
- The helper `bigbody.py`, which measured the connection resets, and `ref_server.py` stayed in the user temp directory. They are not part of the spike.

## Files

- `server-rs/spikes/rmcp-tasks/Cargo.toml`: standalone package, empty `[workspace]` table.
- `server-rs/spikes/rmcp-tasks/src/main.rs`: server, fake job table, `compat` layer, bearer layer.
- `server-rs/spikes/rmcp-tasks/probe.py`: probe client. Options: `--url`, `--token`, `--target rust|python`, `--only <text>`.
- `server-rs/spikes/rmcp-tasks/.gitignore`: `/target`.
