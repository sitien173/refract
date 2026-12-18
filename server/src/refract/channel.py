"""Stdio MCP channel for session replies."""

from __future__ import annotations

import asyncio
import json
import os
from typing import Any
from urllib.request import Request

from mcp import types
from mcp.server import Server
from mcp.server.context import ServerRequestContext
from mcp.server.stdio import stdio_server
from pydantic import Field

from refract.config import refract_home
from refract.daemon_control import netloc, open_direct
from refract.watch import _loopback


def _post(path: str, body: dict[str, Any]) -> dict[str, Any]:
    data = json.loads((refract_home() / "daemon.json").read_text(encoding="utf-8"))
    host, port, token = data["host"], data["port"], data["ask_token"]
    if not isinstance(host, str) or not _loopback(host) or not isinstance(port, int):
        raise ValueError("Invalid daemon endpoint")
    if isinstance(port, bool) or not 0 < port < 65536 or not isinstance(token, str) or not token:
        raise ValueError("Invalid daemon credentials")
    request = Request(
        f"http://{netloc(host, port)}{path}", data=json.dumps(body).encode(), method="POST",
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    with open_direct(request, 35) as response:
        result = json.load(response)
    if not isinstance(result, dict):
        raise ValueError("Invalid daemon response")  # noqa: TRY004 - preserve malformed-response handling
    return result


class PermissionRequest(types.NotificationParams):
    request_id: str = Field(alias="request_id")
    tool_name: str = Field(alias="tool_name")
    description: str
    input_preview: str = Field(alias="input_preview")


async def _run() -> None:
    session_id = os.environ.get("CLAUDE_CODE_SESSION_ID", "").strip()
    enabled = os.environ.get("CLAUDE_PLUGIN_OPTION_RELAY_MODE") == "channel"
    task: asyncio.Task[None] | None = None
    pending: dict[str, str | None] = {}
    used: set[str] = set()

    async def list_tools(ctx: ServerRequestContext, params: types.PaginatedRequestParams | None) -> types.ListToolsResult:
        if not enabled or not session_id:
            return types.ListToolsResult(tools=[])
        return types.ListToolsResult(tools=[types.Tool(
            name="reply", description="Send a message to the dashboard and Telegram.",
            input_schema={"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
        )])

    async def call_tool(ctx: ServerRequestContext, params: types.CallToolRequestParams) -> types.CallToolResult:
        if not session_id:
            return types.CallToolResult(content=[types.TextContent(type="text", text="Unknown session")], is_error=True)
        text = (params.arguments or {}).get("text")
        if not enabled or params.name != "reply" or not isinstance(text, str) or not text.strip():
            return types.CallToolResult(content=[types.TextContent(type="text", text="Channel unavailable or invalid text")], is_error=True)
        try:
            await asyncio.to_thread(_post, "/session-ask", {
                "kind": "reply", "session_id": session_id, "cwd": os.getcwd(), "message": text, "channel": True,
            })
        except (OSError, ValueError, KeyError):
            return types.CallToolResult(content=[types.TextContent(type="text", text="Daemon unavailable")], is_error=True)
        return types.CallToolResult(content=[types.TextContent(type="text", text='{"ok":true}')], structured_content={"ok": True})

    async def poll(ctx: ServerRequestContext) -> None:
        while True:
            try:
                result = await asyncio.to_thread(_post, "/session-ask/channel", {"session_id": session_id})
                for item in result.get("items", []):
                    if not isinstance(item, dict):
                        continue
                    if "behavior" in item:
                        request_id, behavior, ask_id = item.get("request_id"), item.get("behavior"), item.get("ask_id")
                        if isinstance(request_id, str):
                            while request_id in pending and pending[request_id] is None:
                                await asyncio.sleep(0.01)
                        if not isinstance(request_id, str) or request_id not in pending or pending[request_id] != ask_id or behavior not in {"allow", "deny"}:
                            continue
                        del pending[request_id]
                        used.add(request_id)
                        notification = types.JSONRPCNotification(jsonrpc="2.0", method="notifications/claude/channel/permission", params={
                            "request_id": request_id, "behavior": behavior,
                        })
                    else:
                        notification = types.JSONRPCNotification(jsonrpc="2.0", method="notifications/claude/channel", params={
                            "content": item["reply"], "meta": {"source": item["source"], "ask_id": item["ask_id"]},
                        })
                    await ctx.session.send_notification(notification)  # type: ignore[arg-type]
            except (OSError, ValueError, KeyError, TypeError):
                await asyncio.sleep(1)

    async def permission_request(ctx: ServerRequestContext, params: PermissionRequest) -> None:
        request_id = params.request_id
        if not enabled or not session_id or not request_id or request_id in pending or request_id in used:
            return
        pending[request_id] = None
        try:
            result = await asyncio.to_thread(_post, "/session-ask", {
                "kind": "permission", "session_id": session_id, "cwd": os.getcwd(), "channel": True,
                "request_id": request_id, "tool_name": params.tool_name,
                "description": params.description, "input_preview": params.input_preview,
            })
            ask_id = result.get("id")
            if not isinstance(ask_id, str) or not ask_id:
                raise ValueError("Invalid ask id")
            pending[request_id] = ask_id
        except (OSError, ValueError, KeyError):
            pending.pop(request_id, None)

    async def initialized(ctx: ServerRequestContext, params: types.NotificationParams) -> None:
        nonlocal task
        if enabled and session_id and task is None:
            task = asyncio.create_task(poll(ctx))

    server = Server(
        "refract-channel", instructions='Events arrive as <channel source="refract-channel" ...>. Use reply to send a message to the dashboard and Telegram.',
        on_list_tools=list_tools, on_call_tool=call_tool,
    )
    server.add_notification_handler("notifications/initialized", types.NotificationParams, initialized)
    server.add_notification_handler("notifications/claude/channel/permission_request", PermissionRequest, permission_request)
    try:
        async with stdio_server() as (read, write):
            capabilities = {"claude/channel": {}}
            if enabled and session_id:
                capabilities["claude/channel/permission"] = {}
            await server.run(read, write, server.create_initialization_options(experimental_capabilities=capabilities))
    finally:
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)


def channel() -> int:
    asyncio.run(_run())
    return 0
