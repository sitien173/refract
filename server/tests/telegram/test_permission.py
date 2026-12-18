"""Tests for Telegram permission requests."""

from __future__ import annotations

from types import SimpleNamespace
from typing import Any

import pytest

from refract.scheduling.session_asks import SessionAskClosed
from refract.telegram.relay import MAX_MESSAGE_CHARS, TelegramRelay


class Registry:
    def __init__(self) -> None:
        self.ask = SimpleNamespace(
            id="abcdefgh1234", kind="permission", state="open", cwd="/work/project",
            request_id="request-1", tool_name="Bash <tool>", description="Run & inspect",
            input_preview="<script>& dangerous", verdict=None, source=None,
        )
        self.calls: list[tuple[str, str, str]] = []

    def get(self, ask_id: str) -> Any:
        return self.ask if ask_id == self.ask.id else None

    def resolve_permission(self, ask_id: str, verdict: str, source: str) -> Any:
        self.calls.append((ask_id, verdict, source))
        self.ask.verdict = verdict
        self.ask.source = source
        self.ask.state = "answered"
        return self.ask


class Client:
    def __init__(self) -> None:
        self.messages: list[tuple[str, Any]] = []
        self.callbacks: list[tuple[str, str]] = []
        self.edits: list[tuple[Any, ...]] = []

    def send_message(self, chat: int, text: str, markup: Any = None, **kwargs: Any) -> dict[str, Any]:
        self.messages.append((text, markup))
        return {"result": {"message_id": 101}}

    def answer_callback_query(self, query_id: str, text: str = "") -> None:
        self.callbacks.append((query_id, text))

    def edit_message_reply_markup(self, *args: Any) -> None:
        self.edits.append(args)

    def edit_message_text(self, *args: Any, **kwargs: Any) -> None:
        self.edits.append(args)


def setup() -> tuple[Registry, Client, TelegramRelay]:
    registry, client = Registry(), Client()
    return registry, client, TelegramRelay(registry, client, user_id=42)  # type: ignore[arg-type]


def callback(data: str, *, user: int = 42, chat: int = 42, chat_type: str = "private", message_id: int = 101) -> dict[str, Any]:
    return {"id": "query", "from": {"id": user}, "data": data,
            "message": {"message_id": message_id, "chat": {"id": chat, "type": chat_type}}}


@pytest.mark.parametrize("verdict", ["allow", "deny"])
def test_permission_render_and_verdict(verdict: str) -> None:
    registry, client, relay = setup()
    relay._send_ask(registry.ask)
    text, markup = client.messages[0]
    assert "Bash &lt;tool&gt;" in text
    assert "Run &amp; inspect" in text
    assert "&lt;script&gt;&amp; dangerous" in text
    buttons = [button for row in markup["inline_keyboard"] for button in row]
    assert [button["text"] for button in buttons] == ["Allow", "Deny"]
    assert all(len(button["callback_data"].encode()) <= 64 for button in buttons)
    data = next(button["callback_data"] for button in buttons if button["text"].lower() == verdict)
    relay._on_callback(callback(data))
    assert registry.calls == [(registry.ask.id, verdict, "telegram")]
    relay._close_ask(registry.ask)
    assert client.edits


def test_permission_rejects_untrusted_or_wrong_message_callbacks() -> None:
    registry, client, relay = setup()
    relay._send_ask(registry.ask)
    data = client.messages[0][1]["inline_keyboard"][0][0]["callback_data"]
    for update in (callback(data, user=99), callback(data, chat=99),
                   callback(data, chat_type="group"), callback(data, message_id=999)):
        relay._on_callback(update)
    assert registry.calls == []


def test_permission_preview_is_escaped_and_bounded() -> None:
    registry, client, relay = setup()
    registry.ask.input_preview = "<&" * 5000
    relay._send_ask(registry.ask)
    text = client.messages[0][0]
    assert len(text) <= MAX_MESSAGE_CHARS
    assert "&lt;&amp;" in text
    assert "[Text cut." in text


def test_permission_rejects_invalid_and_stale_callbacks() -> None:
    registry, client, relay = setup()
    relay._send_ask(registry.ask)
    relay._on_callback(callback("p:abcdefgh:maybe:0"))
    assert client.callbacks[-1][1] == "Invalid"
    assert not registry.calls
    registry.ask.state = "expired"
    relay._on_callback(callback("p:abcdefgh:allow:0"))
    assert client.callbacks[-1][1] == "Closed"
    assert not registry.calls
    relay._close_ask(registry.ask)
    assert client.edits[-1][2] == "⏰ Expired"


def test_permission_handles_race_with_another_answer() -> None:
    registry, client, relay = setup()
    relay._send_ask(registry.ask)

    def closed(ask_id: str, verdict: str, source: str) -> Any:
        raise SessionAskClosed(ask_id)

    registry.resolve_permission = closed  # type: ignore[method-assign]
    relay._on_callback(callback("p:abcdefgh:deny:0"))
    assert client.callbacks[-1][1] == "Closed"
    assert client.edits
