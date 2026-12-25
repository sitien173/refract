"""Probe client for the rmcp spike. Run with the server/.venv interpreter:

    server/.venv/Scripts/python.exe -I server-rs/spikes/rmcp-tasks/probe.py --url http://127.0.0.1:18765/mcp --token spike-token

Prints one PASS or FAIL line per capability. Exit code is 1 when any line is FAIL.
--target python marks the checks that need the fake job table as SKIP so the same probe can run against a Python
mcp 2.3.0 reference server and show that its expectations match the Python wire behavior.
"""
from __future__ import annotations

import argparse
import asyncio
import http.client
import json
import sys
import time
import urllib.parse
from dataclasses import dataclass, field
from typing import Any, Callable

PV, CI, CC = (
    "io.modelcontextprotocol/protocolVersion",
    "io.modelcontextprotocol/clientInfo",
    "io.modelcontextprotocol/clientCapabilities",
)
MODERN = "2026-07-28"
LEGACY = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]
TASKS = "io.modelcontextprotocol/tasks"
TASK_CAPS = {"extensions": {TASKS: {}}}
ACCEPT = "application/json, text/event-stream"


@dataclass
class Resp:
    status: int
    headers: dict[str, str]
    body: str
    messages: list[dict[str, Any]] = field(default_factory=list)

    @property
    def ctype(self) -> str:
        return self.headers.get("content-type", "").split(";")[0].strip()

    @property
    def msg(self) -> dict[str, Any]:
        return self.messages[-1] if self.messages else {}

    @property
    def result(self) -> dict[str, Any]:
        return self.msg.get("result") or {}

    @property
    def error(self) -> dict[str, Any]:
        return self.msg.get("error") or {}


class Http:
    def __init__(self, url: str, token: str | None) -> None:
        parts = urllib.parse.urlsplit(url)
        self.host, self.port, self.path = parts.hostname, parts.port, parts.path or "/"
        self.token = token

    def request(self, method: str, body: Any = None, headers: dict[str, str] | None = None, *,
                auth: str | None = "default", timeout: float = 15.0) -> Resp:
        sent = {"Content-Type": "application/json", "Accept": ACCEPT}
        if auth == "default" and self.token:
            sent["Authorization"] = f"Bearer {self.token}"
        elif auth not in (None, "default"):
            sent["Authorization"] = auth
        sent.update(headers or {})
        payload = None if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
        conn = http.client.HTTPConnection(self.host, self.port, timeout=timeout)
        try:
            conn.putrequest(method, self.path, skip_accept_encoding=True)
            for key, value in sent.items():
                conn.putheader(key, value)
            if payload is not None:
                conn.putheader("Content-Length", str(len(payload)))
            conn.endheaders(payload)
            raw = conn.getresponse()
            headers_out = {k.lower(): v for k, v in raw.getheaders()}
            ctype = headers_out.get("content-type", "")
            want = body.get("id") if isinstance(body, dict) else None
            messages: list[dict[str, Any]] = []
            text = ""
            if ctype.startswith("text/event-stream"):
                data: list[str] = []
                while True:
                    line = raw.readline()
                    if not line:
                        break
                    line = line.decode("utf-8").rstrip("\r\n")
                    text += line + "\n"
                    if line.startswith("data:"):
                        data.append(line[5:].lstrip())
                    elif line == "" and data:
                        chunk = "\n".join(data).strip()
                        data = []
                        if chunk:
                            message = json.loads(chunk)
                            messages.append(message)
                            if want is not None and message.get("id") == want and ("result" in message or "error" in message):
                                break
            else:
                text = raw.read().decode("utf-8", "replace")
                if text.strip() and ctype.startswith("application/json"):
                    try:
                        parsed = json.loads(text)
                        messages = parsed if isinstance(parsed, list) else [parsed]
                    except ValueError:
                        pass
            return Resp(raw.status, headers_out, text, messages)
        finally:
            conn.close()


def envelope(version: str = MODERN, caps: dict[str, Any] | None = None, info: bool = True) -> dict[str, Any]:
    meta: dict[str, Any] = {PV: version, CC: {} if caps is None else caps}
    if info:
        meta[CI] = {"name": "probe", "version": "1"}
    return meta


def modern(http_: Http, method: str, params: dict[str, Any] | None = None, *, caps: dict[str, Any] | None = None,
           rid: int = 1, name: str | None = None, headers: dict[str, str] | None = None, meta: dict[str, Any] | None = None,
           auth: str | None = "default") -> Resp:
    sent_params = dict(params or {})
    sent_params["_meta"] = envelope(caps=caps) if meta is None else meta
    sent = {"MCP-Protocol-Version": MODERN, "Mcp-Method": method}
    if name is not None:
        sent["Mcp-Name"] = name
    sent.update(headers or {})
    return http_.request("POST", {"jsonrpc": "2.0", "id": rid, "method": method, "params": sent_params}, sent, auth=auth)


def call_wait(http_: Http, ids: Any, timeout: Any = None, *, caps: dict[str, Any] | None = None, rid: int = 1) -> Resp:
    arguments: dict[str, Any] = {"job_ids": ids}
    if timeout is not None:
        arguments["timeout_s"] = timeout
    return modern(http_, "tools/call", {"name": "wait", "arguments": arguments}, caps=caps, rid=rid, name="wait")


class Legacy:
    """One stateful handshake-era session."""

    def __init__(self, http_: Http, version: str) -> None:
        self.http, self.version, self.sid = http_, version, None
        self.init = http_.request("POST", {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "probe", "version": "1"}}})
        self.sid = self.init.headers.get("mcp-session-id")
        self.negotiated = self.init.result.get("protocolVersion", version)
        if self.sid:
            self.http.request("POST", {"jsonrpc": "2.0", "method": "notifications/initialized"}, self.headers())

    def headers(self) -> dict[str, str]:
        out = {"MCP-Protocol-Version": self.negotiated}
        if self.sid:
            out["Mcp-Session-Id"] = self.sid
        return out

    def call(self, method: str, params: dict[str, Any] | None = None, rid: int = 2) -> Resp:
        body: dict[str, Any] = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            body["params"] = params
        return self.http.request("POST", body, self.headers())

    def wait(self, ids: Any, timeout: Any = None) -> Resp:
        arguments: dict[str, Any] = {"job_ids": ids}
        if timeout is not None:
            arguments["timeout_s"] = timeout
        return self.call("tools/call", {"name": "wait", "arguments": arguments})


# ---------------------------------------------------------------------------------------------------------------
# Checks. Each check returns a detail string and raises AssertionError to FAIL. Expected values come from
# server/src/refract/api/mcp/{app,tasks,responses}.py, server/tests/api/test_mcp_tasks.py and the Python mcp 2.3.0 sources.
# ---------------------------------------------------------------------------------------------------------------

REGISTRY: list[tuple[str, Callable[..., str], bool]] = []
IDLE_SECONDS = 4.0


def check(name: str, needs_jobs: bool = False):
    def wrap(fn):
        REGISTRY.append((name, fn, needs_jobs))
        return fn
    return wrap


def need(condition: Any, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def text_json(result: dict[str, Any]) -> dict[str, Any]:
    return json.loads(result["content"][0]["text"])


async def _client_checks(url: str, token: str | None, mode: str) -> tuple[str, str]:
    import httpx2
    from mcp import Client
    from mcp.client.streamable_http import streamable_http_client

    headers = {"Authorization": f"Bearer {token}"} if token else {}
    transport = streamable_http_client(url, http_client=httpx2.AsyncClient(headers=headers, timeout=20))
    async with Client(transport, mode=mode) as client:
        listed = await client.list_tools()
        ok = await client.call_tool("wait", {"job_ids": ["ready-1"], "timeout_s": 5})
        bad = await client.call_tool("wait", {"job_ids": "x"})
        need([t.name for t in listed.tools] == ["wait"], f"tools {[t.name for t in listed.tools]}")
        need(ok.is_error is False and bad.is_error is True, f"isError ok={ok.is_error} bad={bad.is_error}")
        return client.protocol_version, f"ttl_ms={getattr(listed, 'ttl_ms', None)}"


def _run_client(ctx: "Ctx", mode: str, expect: str) -> str:
    version, extra = asyncio.run(_client_checks(ctx.url, ctx.token, mode))
    need(version == expect, f"negotiated {version}, expected {expect}")
    return f"mcp.Client(mode={mode!r}) negotiated {version}; list_tools, call_tool, isError ok; {extra}"


@dataclass
class Ctx:
    url: str
    token: str | None
    http: Http
    target: str


@check("protocol-2026-07-28-discover")
def _(ctx: Ctx) -> str:
    r = modern(ctx.http, "server/discover")
    need(r.status == 200, f"status {r.status}")
    res = r.result
    need(res.get("resultType") == "complete", f"resultType {res.get('resultType')}")
    need(MODERN in res.get("supportedVersions", []), f"supportedVersions {res.get('supportedVersions')}")
    need(TASKS in res.get("capabilities", {}).get("extensions", {}), "tasks extension not advertised")
    need(isinstance(res.get("ttlMs"), int) and res.get("cacheScope") in ("public", "private"), "cache hint fields")
    return f"supportedVersions={res['supportedVersions']} serverInfo={res.get('_meta', {}).get('io.modelcontextprotocol/serverInfo')}"


@check("protocol-2026-07-28-client-auto")
def _(ctx: Ctx) -> str:
    return _run_client(ctx, "auto", MODERN)


@check("protocol-2026-07-28-client-pinned")
def _(ctx: Ctx) -> str:
    return _run_client(ctx, MODERN, MODERN)


@check("protocol-2026-07-28-error-ladder")
def _(ctx: Ctx) -> str:
    h = ctx.http
    mismatch = modern(h, "tools/list", headers={"Mcp-Method": "tools/call"})
    need(mismatch.status == 400 and mismatch.error.get("code") == -32020, f"Mcp-Method mismatch {mismatch.status} {mismatch.error}")
    bad_version = modern(h, "tools/list", meta=envelope("2099-01-01"), headers={"MCP-Protocol-Version": "2099-01-01"})
    need(bad_version.status == 400 and bad_version.error.get("code") == -32022, f"unsupported version {bad_version.status} {bad_version.error}")
    need(MODERN in (bad_version.error.get("data") or {}).get("supported", []), "error data lacks supported list")
    no_meta = h.request("POST", {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
                        {"MCP-Protocol-Version": MODERN, "Mcp-Method": "tools/list"})
    need(no_meta.status == 400 and no_meta.error.get("code") == -32602, f"missing _meta {no_meta.status} {no_meta.error}")
    unknown = modern(h, "nope/nothing")
    need(unknown.status == 404 and unknown.error.get("code") == -32601, f"unknown method {unknown.status} {unknown.error}")
    return "-32020 and -32022 and -32602 and -32601 with HTTP 400, 400, 400, 404"


for _version in LEGACY:
    def _make(version: str):
        @check(f"protocol-{version}-handshake")
        def _(ctx: Ctx) -> str:
            s = Legacy(ctx.http, version)
            need(s.init.status == 200 and s.sid, f"initialize status {s.init.status}, session {s.sid}")
            need(s.negotiated == version, f"negotiated {s.negotiated}")
            listed = s.call("tools/list")
            need([t["name"] for t in listed.result.get("tools", [])] == ["wait"], f"tools/list {listed.msg}")
            called = s.wait(["ready-1"], 5)
            need(called.result.get("isError") is False, f"tools/call {called.msg}")
            return f"initialize echoed {s.negotiated}; tools/list and tools/call ok over session"
    _make(_version)


@check("protocol-legacy-client-handshake")
def _(ctx: Ctx) -> str:
    return _run_client(ctx, "legacy", "2025-11-25")


@check("protocol-legacy-unsupported-version-counter-offer")
def _(ctx: Ctx) -> str:
    s = Legacy(ctx.http, "1999-01-01")
    need(s.negotiated == "2025-11-25", f"negotiated {s.negotiated}")
    return "initialize with 1999-01-01 answers protocolVersion 2025-11-25"


@check("stateful-sessions-sse")
def _(ctx: Ctx) -> str:
    h = ctx.http
    s = Legacy(h, "2025-11-25")
    need(s.sid, "no Mcp-Session-Id on initialize")
    need(s.init.ctype == "text/event-stream", f"initialize content-type {s.init.ctype}")
    listed = s.call("tools/list")
    need(listed.ctype == "text/event-stream", f"tools/list content-type {listed.ctype}")
    no_session = h.request("POST", {"jsonrpc": "2.0", "id": 3, "method": "tools/list"}, {"MCP-Protocol-Version": "2025-11-25"})
    need(no_session.status == 400, f"no session id -> {no_session.status}")
    unknown = h.request("POST", {"jsonrpc": "2.0", "id": 3, "method": "tools/list"},
                        {"MCP-Protocol-Version": "2025-11-25", "Mcp-Session-Id": "nope"})
    need(unknown.status == 404, f"unknown session id -> {unknown.status}")
    return "initialize and tools/list answer text/event-stream; missing session id 400; unknown session id 404"


@check("session-delete-returns-200")
def _(ctx: Ctx) -> str:
    h = ctx.http
    s = Legacy(h, "2025-11-25")
    deleted = h.request("DELETE", None, s.headers())
    need(deleted.status == 200, f"DELETE -> {deleted.status} (Python 200; the mcp client logs a warning for other codes)")
    after = s.call("tools/list")
    need(after.status == 404, f"request after DELETE -> {after.status}")
    return "DELETE 200, then the session id answers 404"


@check("session-idle-timeout-disabled")
def _(ctx: Ctx) -> str:
    s = Legacy(ctx.http, "2025-11-25")
    time.sleep(IDLE_SECONDS)
    r = s.call("tools/list")
    need(r.status == 200 and r.result.get("tools"), f"after {IDLE_SECONDS}s idle -> {r.status} (Python session_idle_timeout=None keeps the session)")
    return f"session still answers tools/list after {IDLE_SECONDS}s idle"


@check("modern-response-content-type")
def _(ctx: Ctx) -> str:
    r = modern(ctx.http, "tools/list")
    need(r.status == 200 and r.result.get("tools"), f"tools/list {r.status}")
    need(r.ctype == "application/json", f"content-type {r.ctype} (Python answers a 2026-07-28 request with JSON unless it streams)")
    need("mcp-session-id" not in r.headers, "2026-07-28 answer set Mcp-Session-Id")
    return "2026-07-28 request answered application/json with no Mcp-Session-Id"


@check("discover-supported-versions-equal-python")
def _(ctx: Ctx) -> str:
    versions = modern(ctx.http, "server/discover").result.get("supportedVersions")
    need(versions == [MODERN], f"supportedVersions {versions}, Python lists only {[MODERN]}")
    return f"supportedVersions {versions}"


@check("bearer-auth")
def _(ctx: Ctx) -> str:
    need(ctx.token, "start the server with a token and pass --token")
    h = ctx.http
    body = {"jsonrpc": "2.0", "id": 1, "method": "server/discover",
            "params": {"_meta": envelope()}}
    hdr = {"MCP-Protocol-Version": MODERN, "Mcp-Method": "server/discover"}
    for label, auth in (("no header", None), ("wrong token", "Bearer wrong"), ("basic scheme", f"Basic {ctx.token}"),
                        ("empty bearer", "Bearer ")):
        r = h.request("POST", body, hdr, auth=auth)
        need(r.status == 401, f"{label} -> {r.status}")
        need(r.headers.get("www-authenticate") == "Bearer" and r.headers.get("cache-control") == "no-store", f"{label} headers {r.headers}")
        need(json.loads(r.body) == {"error": "Unauthorized"}, f"{label} body {r.body!r}")
    for method in ("GET", "DELETE"):
        r = h.request(method, None, auth=None)
        need(r.status == 401, f"{method} without token -> {r.status}")
    two = h.request("POST", body, {**hdr, "X-Dup": "1"}, auth=None)
    need(two.status == 401, f"two-header probe {two.status}")
    ok = h.request("POST", body, hdr, auth=f"bearer {ctx.token}")
    need(ok.status == 200, f"lower-case scheme with the right token -> {ok.status}")
    return "401 with WWW-Authenticate Bearer, Cache-Control no-store and {error: Unauthorized} for no header, wrong token, Basic, empty token, GET, DELETE; 200 for a lower-case scheme"


@check("bearer-auth-unread-body")
def _(ctx: Ctx) -> str:
    need(ctx.token, "start the server with a token and pass --token")
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"pad": "x" * 3_000_000}}).encode()
    codes: list[int] = []
    for _ in range(20):
        codes.append(ctx.http.request("POST", body, auth=None).status)
    need(codes == [401] * 20, f"3 MB body without a token -> {sorted(set(codes))} (a reply sent before the body is read resets the connection)")
    return "20 of 20 POSTs with a 3 MB body and no token got a clean 401"


@check("error-32602")
def _(ctx: Ctx) -> str:
    r = modern(ctx.http, "tasks/get", {"taskId": "missing"}, caps=TASK_CAPS)
    need(r.error.get("code") == -32602 and r.error.get("message") == "Unknown task ID", f"{r.status} {r.msg}")
    need(r.status in (200, 400), f"status {r.status}")
    return f"tasks/get unknown id -> code -32602 'Unknown task ID' (HTTP {r.status} {r.ctype}; Python answers 400 application/json)"


@check("error-32603", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    created = call_wait(h, ["fail-1"], 30, caps=TASK_CAPS)
    tid = created.result.get("taskId")
    need(tid, f"no task {created.msg}")
    failed = modern(h, "tasks/get", {"taskId": tid}, caps=TASK_CAPS, name=tid)
    need(failed.result.get("status") == "failed" and failed.result.get("error", {}).get("code") == -32603, f"failed task {failed.msg}")
    need("private" not in json.dumps(failed.result), "task error leaked text")
    crash = call_wait(h, ["crash-1"], 5, caps=TASK_CAPS)
    need(crash.error.get("code") == -32603, f"handler error {crash.status} {crash.msg}")
    return f"failed task carries error.code -32603; handler error is JSON-RPC -32603 (HTTP {crash.status})"


@check("tool-error-isError")
def _(ctx: Ctx) -> str:
    h = ctx.http
    seen = []
    bad = call_wait(h, "x")
    need(bad.result.get("isError") is True and text_json(bad.result).get("code") == "invalid_request", f"modern bad args {bad.msg}")
    for version in LEGACY:
        s = Legacy(h, version)
        r = s.wait("x")
        need(r.result.get("isError") is True and text_json(r.result).get("code") == "invalid_request", f"{version} bad args {r.msg}")
        unknown = s.wait(["nope-1"], 5)
        need(unknown.result.get("isError") is True, f"{version} unknown job {unknown.msg}")
        seen.append(version)
    unknown_modern = call_wait(h, ["nope-1"], 5)
    need(unknown_modern.result.get("isError") is True, f"modern unknown job {unknown_modern.msg}")
    extra = call_wait(h, ["ready-1"], 5)
    need(extra.result.get("isError") is False, "a good call is not an error")
    return f"invalid arguments and unknown job give result.isError true (not a JSON-RPC error) on 2026-07-28 and {seen}"


@check("progress-notifications-during-call", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    body = {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
        "name": "wait", "arguments": {"job_ids": ["heartbeat-1"], "timeout_s": 5}, "_meta": {"progressToken": "p1"}}}
    legacy = Legacy(h, "2025-11-25")
    old = h.request("POST", {**body, "params": {**body["params"], "_meta": {"progressToken": "p1"}}}, legacy.headers())
    steps = [m for m in old.messages if m.get("method") == "notifications/progress"]
    need(old.ctype == "text/event-stream" and len(steps) == 3 and old.result.get("isError") is False, f"2025-11-25: {old.ctype}, {len(steps)} progress messages, {old.msg}")
    meta = {**envelope(), "progressToken": "p2"}
    new = modern(h, "tools/call", {"name": "wait", "arguments": {"job_ids": ["heartbeat-1"], "timeout_s": 5}}, rid=8, name="wait", meta=meta)
    steps2 = [m for m in new.messages if m.get("method") == "notifications/progress"]
    need(new.ctype == "text/event-stream" and len(steps2) == 3 and new.result.get("isError") is False, f"2026-07-28: {new.ctype}, {len(steps2)} progress messages, {new.msg}")
    return "3 notifications/progress arrive before the result, as SSE, on a 2025-11-25 session and on a 2026-07-28 request"


@check("cache-hints")
def _(ctx: Ctx) -> str:
    r = modern(ctx.http, "tools/list")
    need(r.result.get("ttlMs") == 300000 and r.result.get("cacheScope") == "private", f"ttlMs {r.result.get('ttlMs')} scope {r.result.get('cacheScope')}")
    need(r.result.get("resultType") == "complete", f"resultType {r.result.get('resultType')}")
    for version in LEGACY:
        legacy = Legacy(ctx.http, version).call("tools/list")
        need("ttlMs" not in legacy.result and "cacheScope" not in legacy.result, f"{version} carries cache hints")
    return "2026-07-28 tools/list ttlMs 300000 and cacheScope private; handshake-era lists carry neither"


@check("task-from-tool-call", needs_jobs=True)
def _(ctx: Ctx) -> str:
    r = call_wait(ctx.http, ["slow-1"], 30, caps=TASK_CAPS)
    t = r.result
    need(t.get("resultType") == "task" and str(t.get("taskId", "")).startswith("wait-"), f"{r.msg}")
    need(t.get("status") == "working" and t.get("ttlMs") == 7200000 and t.get("pollIntervalMs") == 10000, f"{t}")
    need("content" not in t, "task result carries tool content")
    return f"tools/call wait returns resultType task, taskId {t['taskId'][:13]}..., status working, ttlMs 7200000, pollIntervalMs 10000"


@check("task-get-lifecycle", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    tid = call_wait(h, ["slow-1"], 30, caps=TASK_CAPS).result["taskId"]
    first = modern(h, "tasks/get", {"taskId": tid}, caps=TASK_CAPS, name=tid).result
    need(first.get("resultType") == "complete" and first.get("status") == "working" and "running" in first.get("statusMessage", ""), f"{first}")
    time.sleep(2.3)
    done = modern(h, "tasks/get", {"taskId": tid}, caps=TASK_CAPS, name=tid).result
    need(done.get("status") == "completed", f"{done}")
    inner = done.get("result", {})
    need(inner.get("resultType") == "complete" and inner.get("isError") is False and inner.get("content") and inner.get("structuredContent"), f"{inner}")
    normal = call_wait(h, ["ready-1"], 0).result
    need(inner["content"][0]["type"] == normal["content"][0]["type"], "task result shape differs from the normal result")
    return "tasks/get: working with statusMessage, then completed with result {resultType, content, structuredContent, isError false}"


@check("task-cancel-and-update", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    tid = call_wait(h, ["slow-1"], 30, caps=TASK_CAPS).result["taskId"]
    upd = modern(h, "tasks/update", {"taskId": tid, "inputResponses": {}}, caps=TASK_CAPS, name=tid)
    need(upd.result, f"tasks/update {upd.msg}")
    cancelled = modern(h, "tasks/cancel", {"taskId": tid}, caps=TASK_CAPS, name=tid)
    need(cancelled.result.get("resultType") == "complete", f"tasks/cancel {cancelled.msg}")
    after = modern(h, "tasks/get", {"taskId": tid}, caps=TASK_CAPS, name=tid).result
    need(after.get("status") == "cancelled" and "result" not in after and "error" not in after, f"{after}")
    return "tasks/update acknowledged; tasks/cancel acknowledged; tasks/get then reports cancelled with no result or error"


@check("tasks-cancel-returns-task-fields", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    tid = call_wait(h, ["slow-1"], 30, caps=TASK_CAPS).result["taskId"]
    cancelled = modern(h, "tasks/cancel", {"taskId": tid}, caps=TASK_CAPS, name=tid).result
    need(cancelled.get("status") == "cancelled" and cancelled.get("taskId") == tid, f"tasks/cancel result {cancelled} (server/tests/api/test_mcp_tasks.py reads result.status)")
    return "tasks/cancel result carries taskId and status cancelled"


@check("tasks-without-mcp-name-header", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    tid = call_wait(h, ["slow-1"], 30, caps=TASK_CAPS).result["taskId"]
    r = modern(h, "tasks/get", {"taskId": tid}, caps=TASK_CAPS)
    need(r.result.get("status") == "working", f"tasks/get without Mcp-Name -> {r.status} {r.msg} (the Python server never requires Mcp-Name for tasks/*)")
    return "tasks/get without an Mcp-Name header is served"


@check("tasks-served-without-client-capability")
def _(ctx: Ctx) -> str:
    r = modern(ctx.http, "tasks/get", {"taskId": "missing"}, name="missing")
    need(r.error.get("code") == -32602, f"without the capability -> {r.status} {r.error} (Python answers -32602 Unknown task ID; rmcp answers -32021)")
    return "tasks/get without the tasks capability still answers -32602 Unknown task ID"


@check("task-fallbacks-without-capability", needs_jobs=True)
def _(ctx: Ctx) -> str:
    h = ctx.http
    plain = call_wait(h, ["slow-1"], 30)
    need(plain.result.get("resultType") == "complete" and plain.result.get("structuredContent", {}).get("job", {}).get("state") == "running", f"no capability {plain.msg}")
    immediate = call_wait(h, ["slow-1"], 0, caps=TASK_CAPS)
    need(immediate.result.get("resultType") == "complete" and "taskId" not in immediate.result, f"timeout 0 {immediate.msg}")
    ready = call_wait(h, ["ready-1"], 30, caps=TASK_CAPS)
    need(ready.result.get("resultType") == "complete" and "taskId" not in ready.result, f"ready job {ready.msg}")
    return "no capability, timeout_s 0 and an already finished job all return a normal complete result, not a task"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="http://127.0.0.1:18765/mcp")
    parser.add_argument("--token", default=None)
    parser.add_argument("--target", choices=("rust", "python"), default="rust")
    parser.add_argument("--only", default=None, help="run only the checks whose name contains this text")
    args = parser.parse_args()
    ctx = Ctx(args.url, args.token, Http(args.url, args.token), args.target)
    failed = 0
    for name, fn, needs_jobs in REGISTRY:
        if args.only and args.only not in name:
            continue
        if needs_jobs and args.target == "python":
            print(f"SKIP {name} - needs the spike fake job table")
            continue
        try:
            detail = fn(ctx)
            print(f"PASS {name} - {detail}")
        except AssertionError as exc:
            failed += 1
            print(f"FAIL {name} - {exc}")
        except Exception as exc:  # a probe crash is a FAIL, not a silent skip
            failed += 1
            print(f"FAIL {name} - {type(exc).__name__}: {exc}")
        sys.stdout.flush()
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
