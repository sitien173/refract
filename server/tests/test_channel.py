"""Tests for the session channel."""

from __future__ import annotations

import asyncio
import os
import queue
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from types import SimpleNamespace
from typing import Any

import pytest
from mcp.client.extension import NotificationBinding
from mcp.client.session import ClientSession
from mcp.shared.memory import create_client_server_memory_streams
from pydantic import BaseModel
from starlette.applications import Starlette

from refract import channel
from refract.api.http import session_ask
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.cli import _parser
from refract.scheduling.hub import Hub
from refract.scheduling.session_asks import SessionAskClosed, SessionAskInvalid, SessionAskRegistry
from tests.api.test_http_session_ask import _dashboard_post, _hook
from tests.test_dashboard_api import api_request


def test_channel_command_is_available() -> None:
    assert _parser().parse_args(["channel"]).command == "channel"


@pytest.mark.asyncio
async def test_answer_before_poll_is_isolated(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(session_ask, "WAIT_S", 0.0)
    registry = SessionAskRegistry(Hub(), timeout_s=600)
    state = DashboardState(runtime=SimpleNamespace(session_asks=registry), ask_token="ask-token-value")
    app = Starlette(routes=register_dashboard_routes(state))
    _, created, _ = await _hook(app, "/session-ask", {
        "kind": "reply", "session_id": "a", "cwd": "", "message": "hello", "channel": True,
    })
    registry.send_reply(created["id"], "answer", "dashboard")
    status, result, _ = await _hook(app, "/session-ask/channel", {"session_id": "b"})
    assert status == 200 and result["items"] == []
    status, result, _ = await _hook(app, "/session-ask/channel", {"session_id": "a"})
    assert status == 200 and result["items"] == [
        {"ask_id": created["id"], "reply": "answer", "source": "dashboard"},
    ]
    assert (await _hook(app, "/session-ask/channel", {"session_id": "a"}))[1]["items"] == []


@pytest.mark.asyncio
async def test_channel_poll_renews_only_its_own_marked_asks(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(session_ask, "WAIT_S", 0.0)
    now = [0.0]
    registry = SessionAskRegistry(Hub(), timeout_s=600, clock=lambda: now[0])
    state = DashboardState(runtime=SimpleNamespace(session_asks=registry), ask_token="ask-token-value")
    app = Starlette(routes=register_dashboard_routes(state))
    for session_id, marked in [("a", True), ("b", True), ("c", False)]:
        await _hook(app, "/session-ask", {
            "kind": "reply", "session_id": session_id, "cwd": "", "message": "m", "channel": marked,
        })
    now[0] = 50.0
    assert (await _hook(app, "/session-ask/channel", {"session_id": "a"}, headers=()))[0] == 401
    await _hook(app, "/session-ask/channel", {"session_id": "a"})
    now[0] = 61.0
    registry.sweep()
    assert [ask.session_id for ask in registry.open_asks()] == ["a"]
    for moment in (100.0, 150.0):
        now[0] = moment
        await _hook(app, "/session-ask/channel", {"session_id": "a"})
        registry.sweep()
    assert [ask.session_id for ask in registry.open_asks()] == ["a"]
    ask = registry.open_asks()[0]
    registry.send_reply(ask.id, "telegram answer", "telegram")
    result = (await _hook(app, "/session-ask/channel", {"session_id": "a"}))[1]
    assert result["items"] == [{"ask_id": ask.id, "reply": "telegram answer", "source": "telegram"}]


def test_permission_first_verdict_wins_and_invalid_verdict_is_rejected() -> None:
    registry = SessionAskRegistry(Hub(), timeout_s=600)
    ask = registry.create_permission(session_id="s1", cwd="/work", request_id="req-1", tool_name="Bash", description="Run", input_preview="ls")
    assert (ask.kind, ask.request_id, ask.tool_name, ask.description, ask.input_preview) == ("permission", "req-1", "Bash", "Run", "ls")
    assert registry.sweep()[1] == [ask]
    with pytest.raises(SessionAskInvalid):
        registry.resolve_permission(ask.id, "maybe", "dashboard")
    assert ask.state == "open"
    assert registry.resolve_permission(ask.id, "allow", "dashboard").verdict == "allow"
    with pytest.raises(SessionAskClosed):
        registry.resolve_permission(ask.id, "deny", "telegram")
    with pytest.raises(KeyError):
        registry.resolve_permission("unknown", "allow", "dashboard")


@pytest.mark.asyncio
async def test_permission_ask_is_created_and_verdict_delivered_once(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(session_ask, "WAIT_S", 0.0)
    registry = SessionAskRegistry(Hub(), timeout_s=600)
    state = DashboardState(runtime=SimpleNamespace(session_asks=registry), ask_token="ask-token-value")
    app = Starlette(routes=register_dashboard_routes(state))
    status, created, _ = await _hook(app, "/session-ask", {
        "kind": "permission", "session_id": "a", "cwd": "", "request_id": "request-1",
        "tool_name": "Bash", "description": "Run", "input_preview": "ls", "channel": True,
    })
    assert status == 200
    ask = registry.get(created["id"])
    assert ask is not None and ask.kind == "permission"
    status, listing, _ = await api_request(app, "/dashboard/api/session-questions", method="GET")
    assert status == 200
    assert {key: listing["items"][0][key] for key in ("request_id", "tool_name", "description", "input_preview")} == {
        "request_id": "request-1", "tool_name": "Bash", "description": "Run", "input_preview": "ls",
    }
    path = f"/dashboard/api/session-questions/{ask.id}/answer"
    assert (await _dashboard_post(app, path, {"verdict": "maybe"}))[0] == 400
    assert (await _dashboard_post(app, path, {"verdict": "allow"}))[0] == 200
    assert (await _dashboard_post(app, path, {"verdict": "deny"}))[0] == 409
    assert (await _dashboard_post(app, "/dashboard/api/session-questions/unknown/answer", {"verdict": "allow"}))[0] == 404
    assert (await _hook(app, "/session-ask/channel", {"session_id": "b"}))[1]["items"] == []
    items = (await _hook(app, "/session-ask/channel", {"session_id": "a"}))[1]["items"]
    assert items == [{"ask_id": ask.id, "request_id": "request-1", "behavior": "allow"}]
    assert (await _hook(app, "/session-ask/channel", {"session_id": "a"}))[1]["items"] == []


class ChannelParams(BaseModel):
    content: str
    meta: dict[str, str]


class PermissionParams(BaseModel):
    request_id: str
    behavior: str


@pytest.mark.asyncio
async def test_permission_transport_preserves_id_and_drops_unknown_and_duplicate(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("CLAUDE_CODE_SESSION_ID", "session-a")
    monkeypatch.setenv("CLAUDE_PLUGIN_OPTION_RELAY_MODE", "channel")
    events: asyncio.Queue[PermissionParams] = asyncio.Queue()
    answers: queue.Queue[dict[str, Any]] = queue.Queue()
    requests: list[dict[str, Any]] = []

    def post(path: str, body: dict[str, Any]) -> dict[str, Any]:
        if path == "/session-ask":
            requests.append(body)
            return {"id": "ask-1"}
        try:
            return answers.get(timeout=0.05)
        except queue.Empty:
            return {"items": []}

    monkeypatch.setattr(channel, "_post", post)
    binding = NotificationBinding(method="notifications/claude/channel/permission", params_type=PermissionParams, handler=events.put)
    async with _memory_channel(monkeypatch, binding) as client:
        await client._dispatcher.notify("notifications/claude/channel/permission_request", {
            "request_id": "req-1", "tool_name": "Bash", "description": "Run", "input_preview": "ls",
        })
        for _ in range(100):
            if requests:
                break
            await asyncio.sleep(0.01)
        assert requests and requests[0]["request_id"] == "req-1"
        answers.put({"items": [
            {"ask_id": "other", "request_id": "unknown", "behavior": "allow"},
            {"ask_id": "ask-1", "request_id": "req-1", "behavior": "allow"},
            {"ask_id": "ask-1", "request_id": "req-1", "behavior": "deny"},
        ]})
        event = await asyncio.wait_for(events.get(), 2)
        assert (event.request_id, event.behavior) == ("req-1", "allow")
        await asyncio.sleep(0.1)
        assert events.empty()


@asynccontextmanager
async def _memory_channel(monkeypatch: pytest.MonkeyPatch, binding: NotificationBinding):
    async with create_client_server_memory_streams() as (client_streams, server_streams):
        @asynccontextmanager
        async def stdio() -> AsyncIterator[Any]:
            yield server_streams

        monkeypatch.setattr(channel, "stdio_server", stdio)
        server = asyncio.create_task(channel._run())
        try:
            async with ClientSession(*client_streams, notification_bindings=[binding]) as client:
                await client.initialize()
                yield client
        finally:
            server.cancel()
            await asyncio.gather(server, return_exceptions=True)


@pytest.mark.asyncio
async def test_mcp_transport_delivers_channel_notification_and_reply(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("CLAUDE_CODE_SESSION_ID", "session-a")
    monkeypatch.setenv("CLAUDE_PLUGIN_OPTION_RELAY_MODE", "channel")
    received: asyncio.Queue[ChannelParams] = asyncio.Queue()
    answers: queue.Queue[dict[str, Any]] = queue.Queue()
    requests: list[tuple[str, dict[str, Any]]] = []
    answers.put({"items": [{"ask_id": "ask-1", "reply": "hello", "source": "telegram"}]})

    def post(path: str, body: dict[str, Any]) -> dict[str, Any]:
        requests.append((path, body))
        if path == "/session-ask/channel":
            try:
                return answers.get(timeout=0.05)
            except queue.Empty:
                return {"items": []}
        return {"id": "ask-2"}

    monkeypatch.setattr(channel, "_post", post)
    binding = NotificationBinding(method="notifications/claude/channel", params_type=ChannelParams, handler=received.put)
    async with _memory_channel(monkeypatch, binding) as client:
        event = await asyncio.wait_for(received.get(), 2)
        assert event.content == "hello"
        assert event.meta == {"ask_id": "ask-1", "source": "telegram"}
        result = await client.call_tool("reply", {"text": "outbound"})
        assert result.structured_content == {"ok": True}
        assert ("/session-ask", {
            "kind": "reply", "session_id": "session-a", "cwd": os.getcwd(),
            "message": "outbound", "channel": True,
        }) in requests


@pytest.mark.asyncio
@pytest.mark.parametrize("mode,session,error", [
    ("channel", "", "Unknown session"),
    ("channel", None, "Unknown session"),
    ("hooks", "session-a", "Channel unavailable or invalid text"),
    (None, "session-a", "Channel unavailable or invalid text"),
])
async def test_mcp_transport_stays_idle_without_session_or_in_hooks_mode(
    monkeypatch: pytest.MonkeyPatch, mode: str | None, session: str | None, error: str,
) -> None:
    if session is None:
        monkeypatch.delenv("CLAUDE_CODE_SESSION_ID", raising=False)
    else:
        monkeypatch.setenv("CLAUDE_CODE_SESSION_ID", session)
    if mode is None:
        monkeypatch.delenv("CLAUDE_PLUGIN_OPTION_RELAY_MODE", raising=False)
    else:
        monkeypatch.setenv("CLAUDE_PLUGIN_OPTION_RELAY_MODE", mode)
    calls: list[str] = []
    def post(path: str, body: dict[str, Any]) -> dict[str, Any]:
        calls.append(path)
        return {}

    async def receive(params: ChannelParams) -> None:
        raise AssertionError("Unexpected channel notification")

    monkeypatch.setattr(channel, "_post", post)
    binding = NotificationBinding(method="notifications/claude/channel", params_type=ChannelParams, handler=receive)
    async with _memory_channel(monkeypatch, binding) as client:
        assert (await client.list_tools()).tools == []
        assert client._initialize_result is not None
        assert "claude/channel/permission" not in (client._initialize_result.capabilities.experimental or {})
        await client._dispatcher.notify("notifications/claude/channel/permission_request", {
            "request_id": "req-1", "tool_name": "Bash", "description": "Run", "input_preview": "ls",
        })
        result = await client.call_tool("reply", {"text": "outbound"})
        assert result.is_error is True
        assert result.content[0].text == error
        await asyncio.sleep(0.05)
        assert calls == []
