"""Tests for the Telegram relay against a local fake Bot API and a real registry."""

from __future__ import annotations

import asyncio
import json
import logging
import threading
import time
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest
import pytest_asyncio

from refract.scheduling.hub import Hub
from refract.scheduling.session_asks import (
    REPLY_NOTIFY_DELAY_S,
    SessionAsk,
    SessionAskRegistry,
)
from refract.telegram import relay as relay_module
from refract.telegram.bot import TelegramBotClient
from refract.telegram.relay import TelegramRelay

TOKEN = "123456:RELAY-TOKEN"
USER = 4242
OTHER_USER = 9999
QUESTION = "Which database?"
SECOND = "Which cache?"
SINGLE = {"header": "DB", "question": QUESTION, "multiSelect": False, "options": [
    {"label": "Postgres", "description": "Relational"},
    {"label": "SQLite", "description": "Embedded"},
]}
MULTI = {"header": "Cache", "question": SECOND, "multiSelect": True, "options": [
    {"label": "Redis", "description": "In memory"},
    {"label": "Memcached", "description": "Simple"},
    {"label": "None", "description": "No cache"},
]}


@dataclass
class Call:
    method: str
    body: dict[str, Any]


@dataclass
class FakeApi:
    base_url: str = ""
    calls: list[Call] = field(default_factory=list)
    updates: list[dict[str, Any]] = field(default_factory=list)
    next_update_id: int = 1
    next_message_id: int = 100
    # method -> list of behaviors consumed in order: an HTTP status int, "drop", or None for success.
    script: dict[str, list[int | str | None]] = field(default_factory=dict)
    lock: threading.Lock = field(default_factory=threading.Lock)

    def of(self, method: str) -> list[dict[str, Any]]:
        with self.lock:
            return [call.body for call in self.calls if call.method == method]

    def push(self, update: dict[str, Any]) -> None:
        with self.lock:
            update["update_id"] = self.next_update_id
            self.next_update_id += 1
            self.updates.append(update)

    def message(self, text: str, *, reply_to: int | None = None, user: int = USER, chat_type: str = "private") -> None:
        body: dict[str, Any] = {"message_id": 1, "from": {"id": user}, "chat": {"id": user, "type": chat_type}, "text": text}
        if reply_to is not None:
            body["reply_to_message"] = {"message_id": reply_to}
        self.push({"message": body})

    def tap(self, data: str, message_id: int, *, user: int = USER, chat_type: str = "private") -> None:
        self.push({"callback_query": {
            "id": f"cb{self.next_update_id}", "from": {"id": user}, "data": data,
            "message": {"message_id": message_id, "chat": {"id": user, "type": chat_type}},
        }})


def _make_api() -> tuple[FakeApi, ThreadingHTTPServer]:
    api = FakeApi()

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8")) if length else {}
            method = self.path.rsplit("/", 1)[1]
            with api.lock:
                api.calls.append(Call(method, body))
                behavior = api.script.get(method, []).pop(0) if api.script.get(method) else None
                result: Any = True
                if method == "sendMessage":
                    api.next_message_id += 1
                    result = {"message_id": api.next_message_id}
                elif method == "getUpdates":
                    offset = body.get("offset") or 0
                    api.updates = [u for u in api.updates if u["update_id"] >= offset]
                    result = list(api.updates)
            if behavior == "drop":
                self.close_connection = True
                return
            if isinstance(behavior, int):
                payload = {"ok": False, "error_code": behavior, "description": f"bad {TOKEN}", "parameters": {"retry_after": 0}}
                status = behavior
            else:
                payload = {"ok": True, "result": result}
                status = 200
            if method == "getUpdates" and not result:
                time.sleep(0.02)
            encoded = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)

        def log_message(self, format: str, *args: Any) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    api.base_url = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()
    return api, server


@dataclass
class Harness:
    api: FakeApi
    registry: SessionAskRegistry
    relay: TelegramRelay
    now: list[float]

    def question(self, *questions: dict[str, Any]) -> SessionAsk:
        ask = self.registry.create_question(session_id="s1", cwd="/work/proj", questions=list(questions))
        self.deliver_due()
        return ask

    def reply(self, session_id: str = "s1") -> SessionAsk:
        return self.registry.create_reply(session_id=session_id, cwd="/work/proj", message="Should I continue?")

    def deliver_due(self) -> None:
        _, due = self.registry.sweep()
        for ask in due:
            self.relay.on_due(ask)

    async def advance(self, seconds: float) -> None:
        """Move the clock in 30 s steps. A waiting hook renews the lease of each open ask."""
        while seconds > 0:
            step = min(30.0, seconds)
            self.now[0] += step
            seconds -= step
            for ask in self.registry.open_asks():
                await self.registry.wait(ask.id, 0)
            self.deliver_due()


async def eventually(check: Callable[[], bool], timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        await asyncio.sleep(0.01)
    raise AssertionError("Condition not reached in time")


def _buttons(markup: dict[str, Any]) -> list[dict[str, Any]]:
    return [button for row in markup["inline_keyboard"] for button in row]


def _sent_messages(api: FakeApi) -> list[dict[str, Any]]:
    return api.of("sendMessage")


def _first_message_id(api: FakeApi, index: int = 0) -> int:
    # The fake API numbers messages from 101 in send order.
    return 101 + index


@pytest_asyncio.fixture
async def harness(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> AsyncIterator[Harness]:
    for key in ("HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    monkeypatch.setattr(relay_module, "POLL_TIMEOUT_S", 1)
    caplog.set_level(logging.DEBUG, logger="refract")
    api, server = _make_api()
    now = [1000.0]
    registry = SessionAskRegistry(Hub(), timeout_s=600, clock=lambda: now[0])
    relay = TelegramRelay(registry, TelegramBotClient(TOKEN, base_url=api.base_url), user_id=USER)
    await relay.start()
    try:
        yield Harness(api, registry, relay, now)
    finally:
        await relay.stop()
        server.shutdown()
        server.server_close()
        dump = caplog.text + " ".join(f"{r.getMessage()} {r.__dict__}" for r in caplog.records)
        assert TOKEN not in dump
        assert "api.telegram.org/bot" not in dump
        assert api.base_url not in dump


@pytest.mark.asyncio
async def test_single_choice_tap_answers_the_ask_and_every_callback_data_fits(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    sent = _sent_messages(harness.api)[0]
    assert "Which database?" in sent["text"]
    assert "• <b>Postgres</b>: Relational" in sent["text"]
    assert sent["parse_mode"] == "HTML"
    buttons = _buttons(sent["reply_markup"])
    assert [b["text"] for b in buttons] == ["Postgres", "SQLite", "Other"]
    sid = ask.id[:8]
    assert [b["callback_data"] for b in buttons] == [f"s:{sid}:0:0", f"s:{sid}:0:1", f"o:{sid}:0:0"]
    assert all(len(b["callback_data"].encode()) <= 64 for b in buttons)

    harness.api.tap(buttons[1]["callback_data"], _first_message_id(harness.api))
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    answered = harness.registry.get(ask.id)
    assert answered is not None
    assert answered.answers == {QUESTION: "SQLite"}
    assert answered.source == "telegram"
    await eventually(lambda: bool(harness.api.of("editMessageText")))
    edit = harness.api.of("editMessageText")[0]
    assert edit["text"] == "✅ Answered in Telegram: <b>SQLite</b>"
    assert edit["parse_mode"] == "HTML"
    assert edit["reply_markup"] == {"inline_keyboard": []}
    assert harness.api.of("answerCallbackQuery")


@pytest.mark.asyncio
async def test_multi_choice_toggles_redraw_and_done_commits(harness: Harness) -> None:
    ask = harness.question(MULTI)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    markup = _sent_messages(harness.api)[0]["reply_markup"]
    labels = [b["text"] for b in _buttons(markup)]
    assert labels == ["[ ] Redis", "[ ] Memcached", "[ ] None", "Other", "Done"]
    sid = ask.id[:8]
    mid = _first_message_id(harness.api)

    harness.api.tap(f"t:{sid}:0:2", mid)
    harness.api.tap(f"t:{sid}:0:0", mid)
    harness.api.tap(f"t:{sid}:0:2", mid)
    await eventually(lambda: len(harness.api.of("editMessageReplyMarkup")) == 3)
    last = harness.api.of("editMessageReplyMarkup")[-1]
    assert [b["text"] for b in _buttons(last["reply_markup"])] == ["[x] Redis", "[ ] Memcached", "[ ] None", "Other", "Done"]
    assert harness.registry.get(ask.id).state == "open"  # type: ignore[union-attr]

    harness.api.tap(f"d:{sid}:0:0", mid)
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    assert harness.registry.get(ask.id).answers == {SECOND: "Redis"}  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_done_with_no_selection_keeps_the_ask_open(harness: Harness) -> None:
    ask = harness.question(MULTI)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.api.tap(f"d:{ask.id[:8]}:0:0", _first_message_id(harness.api))
    await eventually(lambda: bool(harness.api.of("answerCallbackQuery")))
    assert "Select" in harness.api.of("answerCallbackQuery")[0]["text"]
    assert harness.registry.get(ask.id).state == "open"  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_other_sends_force_reply_and_a_text_reply_answers(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.api.tap(f"o:{ask.id[:8]}:0:0", _first_message_id(harness.api))
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    prompt = _sent_messages(harness.api)[1]
    assert prompt["reply_markup"]["force_reply"] is True

    harness.api.message("MySQL please", reply_to=_first_message_id(harness.api, 1))
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    assert harness.registry.get(ask.id).answers == {QUESTION: "MySQL please"}  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_other_text_joins_multi_choice_selection(harness: Harness) -> None:
    ask = harness.question(MULTI)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    sid, mid = ask.id[:8], _first_message_id(harness.api)
    harness.api.tap(f"t:{sid}:0:1", mid)
    harness.api.tap(f"o:{sid}:0:0", mid)
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    harness.api.message("Valkey", reply_to=_first_message_id(harness.api, 1))
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    assert harness.registry.get(ask.id).answers == {SECOND: "Memcached, Valkey"}  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_a_text_that_is_not_a_reply_to_a_prompt_is_ignored(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.api.message("plain text")
    harness.api.message("wrong target", reply_to=555)
    await asyncio.sleep(0.2)
    assert harness.registry.get(ask.id).state == "open"  # type: ignore[union-attr]
    assert len(_sent_messages(harness.api)) == 1


@pytest.mark.asyncio
async def test_two_questions_send_two_messages_and_commit_once_after_both(harness: Harness) -> None:
    ask = harness.question(SINGLE, MULTI)
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    sid = ask.id[:8]
    harness.api.tap(f"s:{sid}:0:0", _first_message_id(harness.api, 0))
    await eventually(lambda: len(harness.api.of("answerCallbackQuery")) == 1)
    assert harness.registry.get(ask.id).state == "open"  # type: ignore[union-attr]

    harness.api.tap(f"t:{sid}:1:0", _first_message_id(harness.api, 1))
    harness.api.tap(f"t:{sid}:1:1", _first_message_id(harness.api, 1))
    harness.api.tap(f"d:{sid}:1:0", _first_message_id(harness.api, 1))
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    assert harness.registry.get(ask.id).answers == {QUESTION: "Postgres", SECOND: "Redis, Memcached"}  # type: ignore[union-attr]
    await eventually(lambda: len(harness.api.of("editMessageText")) == 2)


@pytest.mark.asyncio
async def test_reply_request_goes_to_telegram_only_after_120_seconds(harness: Harness) -> None:
    ask = harness.reply()
    await harness.advance(REPLY_NOTIFY_DELAY_S - 1)
    await asyncio.sleep(0.1)
    assert _sent_messages(harness.api) == []

    await harness.advance(1)
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    sent, prompt = _sent_messages(harness.api)
    assert "Should I continue?" in sent["text"]
    assert "reply_markup" not in sent
    assert prompt["reply_markup"]["force_reply"] is True
    text_id = _first_message_id(harness.api)

    harness.api.message("Yes, go on", reply_to=text_id + 1)
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]
    answered = harness.registry.get(ask.id)
    assert answered is not None
    assert (answered.reply, answered.source) == ("Yes, go on", "telegram")
    await eventually(lambda: bool(harness.api.of("editMessageText")))
    assert harness.api.of("editMessageText")[0]["text"] == "✅ Replied"
    assert [edit["message_id"] for edit in harness.api.of("editMessageText")] == [text_id]


@pytest.mark.asyncio
async def test_dashboard_answer_edits_the_message_and_removes_buttons(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.registry.answer(ask.id, {QUESTION: "Postgres"}, "dashboard")
    await eventually(lambda: bool(harness.api.of("editMessageText")))
    edit = harness.api.of("editMessageText")[0]
    assert edit["text"] == "✅ Answered in dashboard: <b>Postgres</b>"
    assert edit["parse_mode"] == "HTML"
    assert edit["reply_markup"] == {"inline_keyboard": []}
    assert edit["message_id"] == _first_message_id(harness.api)


@pytest.mark.asyncio
async def test_deadline_edits_to_expired(harness: Harness) -> None:
    harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.now[0] += 601
    harness.registry.sweep()
    await eventually(lambda: bool(harness.api.of("editMessageText")))
    assert harness.api.of("editMessageText")[0]["text"] == "⏰ Expired, answer in terminal"


@pytest.mark.asyncio
async def test_lapsed_lease_edits_to_closed(harness: Harness) -> None:
    harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.now[0] += 61
    harness.registry.sweep()
    await eventually(lambda: bool(harness.api.of("editMessageText")))
    assert harness.api.of("editMessageText")[0]["text"] == "🚫 Closed"


@pytest.mark.asyncio
async def test_reply_edits_for_dashboard_terminal_and_replacement(harness: Harness) -> None:
    first = harness.reply("a")
    second = harness.reply("b")
    third = harness.reply("c")
    await harness.advance(REPLY_NOTIFY_DELAY_S)
    await eventually(lambda: len(_sent_messages(harness.api)) == 6)
    mids = {ask.id: 101 + 2 * index for index, ask in enumerate([first, second, third])}

    harness.registry.send_reply(first.id, "ok", "dashboard")
    harness.registry.close_session("b")
    replacement = harness.reply("c")
    await eventually(lambda: len(harness.api.of("editMessageText")) == 3)
    texts = {edit["message_id"]: edit["text"] for edit in harness.api.of("editMessageText")}
    assert texts[mids[first.id]] == "✅ Replied in dashboard"
    assert texts[mids[second.id]] == "⌨️ Answered in terminal"
    assert texts[mids[third.id]] == "🚫 Closed"
    assert replacement.state == "open"


@pytest.mark.asyncio
async def test_tap_on_a_closed_or_unknown_ask_replies_closed_and_removes_buttons(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.registry.answer(ask.id, {QUESTION: "Postgres"}, "dashboard")
    harness.api.tap(f"s:{ask.id[:8]}:0:1", 101)
    harness.api.tap("s:deadbeef:0:0", 777)
    await eventually(lambda: len(harness.api.of("editMessageReplyMarkup")) == 2)
    assert [call["text"] for call in harness.api.of("answerCallbackQuery")] == ["Closed", "Closed"]
    removed = harness.api.of("editMessageReplyMarkup")
    assert {(item["message_id"]) for item in removed} == {101, 777}
    assert harness.registry.get(ask.id).answers == {QUESTION: "Postgres"}  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_updates_from_another_user_or_a_group_chat_are_ignored(harness: Harness) -> None:
    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    sid = ask.id[:8]
    harness.api.tap(f"s:{sid}:0:0", 101, user=OTHER_USER)
    harness.api.tap(f"s:{sid}:0:0", 101, chat_type="group")
    harness.api.message("hijack", reply_to=101, user=OTHER_USER)
    harness.api.message("group", reply_to=101, chat_type="supergroup")
    marker_before = len(harness.api.of("getUpdates"))
    await eventually(lambda: len(harness.api.of("getUpdates")) >= marker_before + 3)
    assert harness.registry.get(ask.id).state == "open"  # type: ignore[union-attr]
    assert harness.api.of("answerCallbackQuery") == []
    assert len(_sent_messages(harness.api)) == 1
    assert harness.api.of("editMessageReplyMarkup") == []


@pytest.mark.asyncio
async def test_long_text_is_cut_to_4096_with_a_dashboard_line(harness: Harness) -> None:
    long_question = {**SINGLE, "question": "Q" * 6000}
    harness.question(long_question)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    text = _sent_messages(harness.api)[0]["text"]
    assert len(text) <= 4096
    assert text.endswith("The full text is in the dashboard.]")


@pytest.mark.asyncio
async def test_many_long_options_keep_callback_data_within_64_bytes(harness: Harness) -> None:
    options = [{"label": f"Option {i} " + "x" * 200, "description": "d"} for i in range(30)]
    harness.question({"question": "Pick", "multiSelect": True, "options": options})
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    buttons = _buttons(_sent_messages(harness.api)[0]["reply_markup"])
    assert len(buttons) == 32
    assert all(len(b["callback_data"].encode()) <= 64 for b in buttons)


@pytest.mark.asyncio
async def test_rate_limited_send_is_retried_and_delivers_one_message(harness: Harness) -> None:
    harness.api.script["sendMessage"] = [429]
    harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    await asyncio.sleep(0.1)
    assert len(_sent_messages(harness.api)) == 2  # one 429 attempt and one delivery


@pytest.mark.asyncio
async def test_send_after_a_network_error_is_not_retried(harness: Harness) -> None:
    harness.api.script["sendMessage"] = ["drop"]
    harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    await asyncio.sleep(0.3)
    assert len(_sent_messages(harness.api)) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 403, 409])
async def test_fatal_poll_error_stops_the_relay_with_one_log_line(
    harness: Harness, caplog: pytest.LogCaptureFixture, status: int
) -> None:
    harness.api.script["getUpdates"] = [status]
    await eventually(lambda: not harness.relay.running)
    stopped = [r for r in caplog.records if r.name.startswith("refract.telegram.relay") and r.levelno >= logging.ERROR]
    assert len(stopped) == 1
    assert str(status) in stopped[0].getMessage()
    polls = len(harness.api.of("getUpdates"))
    harness.question(SINGLE)
    await asyncio.sleep(0.2)
    assert len(harness.api.of("getUpdates")) == polls
    assert _sent_messages(harness.api) == []


@pytest.mark.asyncio
async def test_network_errors_back_off_from_1_to_30_seconds_and_recover(
    harness: Harness, monkeypatch: pytest.MonkeyPatch
) -> None:
    delays: list[float] = []
    monkeypatch.setattr(harness.relay, "_sleep", lambda delay: delays.append(delay) or False)
    harness.api.script["getUpdates"] = ["drop"] * 7
    await eventually(lambda: len(delays) == 7)
    assert delays == [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0]

    ask = harness.question(SINGLE)
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    harness.api.tap(f"s:{ask.id[:8]}:0:0", 101)
    await eventually(lambda: harness.registry.get(ask.id).state == "answered")  # type: ignore[union-attr]


@pytest.mark.asyncio
async def test_backoff_resets_after_a_good_poll(harness: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    delays: list[float] = []
    monkeypatch.setattr(harness.relay, "_sleep", lambda delay: delays.append(delay) or False)
    harness.api.script["getUpdates"] = ["drop", "drop", None, "drop"]
    await eventually(lambda: len(delays) == 3)
    assert delays == [1.0, 2.0, 1.0]


@pytest.mark.asyncio
async def test_stop_leaves_no_thread_and_ignores_later_work(harness: Harness) -> None:
    assert any(t.name == "refract-telegram" for t in threading.enumerate())
    await harness.relay.stop()
    assert not any(t.name == "refract-telegram" for t in threading.enumerate())
    assert not harness.relay.running
    harness.question(SINGLE)
    await asyncio.sleep(0.1)
    assert _sent_messages(harness.api) == []


# Wiring: `refract serve` and `Runtime`


def _daemon_config(home: Any) -> str:
    return """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker = "primary"
"""


@pytest.mark.asyncio
async def test_serve_removes_the_bot_token_from_environ_and_from_workers(
    tmp_path: Any, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    import os
    from types import SimpleNamespace

    import uvicorn

    from refract import cli
    from refract import runtime as runtime_module
    from refract.api.mcp import app as mcp_app
    from refract.runtime import Runtime
    from tests.launchers import install_launcher
    from tests.orchestration_helpers import register_project, repository

    root = repository(tmp_path)
    home = tmp_path / "home"
    home.mkdir()
    (home / "config.toml").write_text(_daemon_config(home), encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    captured = tmp_path / "worker-env.json"
    fake_codex = tmp_path / "fake_codex_env.py"
    fake_codex.write_text(
        f"""import json, os, pathlib, sys
if '--help' in sys.argv:
    print('--json')
    raise SystemExit(0)
pathlib.Path({str(captured)!r}).write_text(json.dumps({{
    'present': 'REFRACT_TELEGRAM_BOT_TOKEN' in os.environ,
    'dump': json.dumps(dict(os.environ)),
}}))
if '-o' in sys.argv:
    pathlib.Path(sys.argv[sys.argv.index('-o') + 1]).write_text('fake provider response')
print(json.dumps({{'type': 'thread.started', 'thread_id': '00000000-0000-4000-8000-000000000002'}}))
print(json.dumps({{'type': 'item.completed', 'item': {{'type': 'agent_message', 'text': 'ok'}}}}))
""",
        encoding="utf-8",
    )
    install_launcher(bin_dir, "codex", fake_codex)
    codex_home = tmp_path / "codex-home"
    (codex_home / "sessions").mkdir(parents=True)
    monkeypatch.setenv("PATH", f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}")
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TOKEN)
    monkeypatch.setattr(runtime_module, "_telegram_token", None)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    caplog.set_level(logging.DEBUG, logger="refract")

    configs: list[Any] = []
    application = SimpleNamespace(state=SimpleNamespace(refract_dashboard=SimpleNamespace()))

    def fake_application(cfg: Any, *, host: str, port: int, logging_overrides: Any) -> Any:
        configs.append(cfg)
        return application

    monkeypatch.setattr(mcp_app, "create_application", fake_application)
    monkeypatch.setattr(uvicorn.Server, "run", lambda self: setattr(self, "started", True))

    cli.main(["serve"])

    assert "REFRACT_TELEGRAM_BOT_TOKEN" not in os.environ
    runtime = Runtime(configs[0])
    await runtime.start()
    try:
        project = register_project(runtime, str(root))
        submitted = await runtime.submit(project.id, "worker", "check env")
        job = await runtime.wait(submitted.job_id, 15)
        assert job.state == "succeeded"
        seen = json.loads(captured.read_text(encoding="utf-8"))
        assert seen["present"] is False
        assert TOKEN not in seen["dump"]
        # The token is set but `[telegram]` is missing: one warning, no relay.
        assert runtime.telegram_relay is None
        warnings = [r for r in caplog.records if r.getMessage().startswith("Telegram bot is off")]
        assert len(warnings) == 1
    finally:
        await runtime.close()
    dump = caplog.text + " ".join(f"{r.getMessage()} {r.__dict__}" for r in caplog.records)
    assert TOKEN not in dump
    assert "api.telegram.org/bot" not in dump


@pytest.mark.asyncio
async def test_runtime_runs_the_relay_only_with_token_and_user_and_stops_it(
    tmp_path: Any, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    from dataclasses import replace

    from refract import runtime as runtime_module
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config as make_config

    api, server = _make_api()
    monkeypatch.setattr(runtime_module, "_telegram_token", None)
    monkeypatch.setattr(runtime_module, "SESSION_ASK_SWEEP_INTERVAL_S", 0.05)
    monkeypatch.setattr(relay_module, "POLL_TIMEOUT_S", 1)
    monkeypatch.setattr(runtime_module, "TelegramBotClient", lambda token: TelegramBotClient(token, base_url=api.base_url))
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    caplog.set_level(logging.DEBUG, logger="refract")
    base = make_config(tmp_path / "home")

    async def started(**kwargs: Any) -> Runtime:
        runtime = Runtime(replace(base, **kwargs.pop("config")), **kwargs)
        await runtime.start()
        return runtime

    try:
        only_token = await started(config={}, telegram_token=TOKEN)
        only_user = await started(config={"telegram_user_id": USER})
        neither = await started(config={})
        for runtime in (only_token, only_user, neither):
            assert runtime.telegram_relay is None
            await runtime.close()
        assert len([r for r in caplog.records if r.getMessage().startswith("Telegram bot is off")]) == 2

        both = await started(config={"telegram_user_id": USER}, telegram_token=TOKEN)
        assert both.telegram_relay is not None
        assert both.telegram_relay.running
        both.session_asks.create_question(session_id="s", cwd="/w/p", questions=[SINGLE])
        await eventually(lambda: len(_sent_messages(api)) == 1)
        await both.close()
        assert not any(t.name == "refract-telegram" for t in threading.enumerate())
        assert both.telegram_relay is None
    finally:
        server.shutdown()
        server.server_close()
    dump = caplog.text + " ".join(f"{r.getMessage()} {r.__dict__}" for r in caplog.records)
    assert TOKEN not in dump
    assert "api.telegram.org/bot" not in dump


@pytest.mark.asyncio
async def test_html_escapes_dynamic_question_and_reply(harness: Harness) -> None:
    value = '<b><script>&"'
    harness.question({**SINGLE, "header": value, "question": value,
                      "options": [{"label": value, "description": value}]})
    await eventually(lambda: len(_sent_messages(harness.api)) == 1)
    text = _sent_messages(harness.api)[0]["text"]
    assert text.count('&lt;b&gt;&lt;script&gt;&amp;"') == 4
    ask = harness.registry.create_reply(session_id="other", cwd="/work/proj", message=value)
    await harness.advance(REPLY_NOTIFY_DELAY_S)
    await eventually(lambda: len(_sent_messages(harness.api)) == 3)
    assert '&lt;b&gt;&lt;script&gt;&amp;"' in _sent_messages(harness.api)[1]["text"]
    assert ask.state == "open"


@pytest.mark.asyncio
async def test_long_reply_html_is_balanced(harness: Harness) -> None:
    from html.parser import HTMLParser

    class Tags(HTMLParser):
        def __init__(self) -> None:
            super().__init__()
            self.stack: list[str] = []

        def handle_starttag(self, tag: str, attrs: Any) -> None:
            self.stack.append(tag)

        def handle_endtag(self, tag: str) -> None:
            assert self.stack.pop() == tag

    harness.registry.create_reply(session_id="long", cwd="/work/proj", message="<&" * 5000)
    await harness.advance(REPLY_NOTIFY_DELAY_S)
    await eventually(lambda: len(_sent_messages(harness.api)) == 2)
    text = _sent_messages(harness.api)[0]["text"]
    parser = Tags()
    parser.feed(text)
    assert not parser.stack
    assert len(text) <= 4096
    assert text.endswith(relay_module.CUT_NOTE)
