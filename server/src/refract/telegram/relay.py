"""Relay of session asks to one Telegram private chat.

One worker thread long-polls the Bot API and sends every outbound call, so the event loop never
blocks and the relay state needs no lock. The registry listener and `on_due` only enqueue work.
"""

from __future__ import annotations

import html
import queue
import threading
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from refract.logging_setup import get_logger
from refract.scheduling.session_asks import (
    MAX_ANSWER_LENGTH,
    SessionAsk,
    SessionAskClosed,
    SessionAskInvalid,
    SessionAskRegistry,
)
from refract.store.pool import run_sync
from refract.telegram.bot import (
    TelegramBotClient,
    TelegramBotError,
    TelegramConflictError,
    TelegramForbiddenError,
    TelegramUnauthorizedError,
)

log = get_logger("telegram.relay")

POLL_TIMEOUT_S = 3
BACKOFF_START_S = 1.0
BACKOFF_MAX_S = 30.0
MAX_MESSAGE_CHARS = 4096
MAX_BUTTON_CHARS = 60
CUT_NOTE = "\n\n[Text cut. The full text is in the dashboard.]"
_FATAL = (TelegramUnauthorizedError, TelegramForbiddenError, TelegramConflictError)


def _format(parts: list[tuple[str, bool]]) -> str:
    """Fit dynamic text before escaping, preserving all static tags."""
    def render(limit: int) -> str:
        result = []
        remaining = limit
        for text, dynamic in parts:
            if dynamic:
                chunk = text[:remaining]
                remaining -= len(chunk)
                result.append(html.escape(chunk, quote=False))
            else:
                result.append(text)
        return "".join(result)

    size = sum(len(text) for text, dynamic in parts if dynamic)
    full = render(size)
    if len(full) <= MAX_MESSAGE_CHARS:
        return full
    low, high = 0, size
    while low < high:
        mid = (low + high + 1) // 2
        if len(render(mid)) + len(CUT_NOTE) <= MAX_MESSAGE_CHARS:
            low = mid
        else:
            high = mid - 1
    return render(low) + CUT_NOTE


@dataclass(slots=True)
class _Sent:
    """Telegram state of one ask. Only the worker thread touches it."""

    ask_id: str
    short_id: str
    message_ids: dict[int, int] = field(default_factory=dict)  # question index -> message ID
    picks: dict[int, set[int]] = field(default_factory=dict)  # multi-choice toggles
    draft: dict[int, str] = field(default_factory=dict)  # committed value per question index
    prompts: dict[int, int] = field(default_factory=dict)  # ForceReply message ID -> question index


class TelegramRelay:
    """Send session asks to `user_id` and turn taps and replies into registry answers."""

    def __init__(self, registry: SessionAskRegistry, client: TelegramBotClient, *, user_id: int) -> None:
        self._registry = registry
        self._client = client
        self._user_id = user_id
        self._stop = threading.Event()
        self._work: queue.SimpleQueue[tuple[str, SessionAsk]] = queue.SimpleQueue()
        self._thread: threading.Thread | None = None
        self._listening = False
        self._sent: dict[str, _Sent] = {}
        self._by_short: dict[str, _Sent] = {}
        self._dead = False

    @property
    def running(self) -> bool:
        thread = self._thread
        return thread is not None and thread.is_alive()

    async def start(self) -> None:
        if self._thread is not None:
            return
        self._client.bind_stop(self._stop)
        if not self._listening:
            self._registry.add_listener(self._on_change)
            self._listening = True
        self._thread = threading.Thread(target=self._run, name="refract-telegram", daemon=True)
        self._thread.start()

    async def stop(self) -> None:
        self._stop.set()
        thread, self._thread = self._thread, None
        if thread is not None:
            await run_sync(thread.join)

    def on_due(self, ask: SessionAsk) -> None:
        """Queue an ask for sending. The sweep calls this once for each due ask."""
        if not self._stop.is_set():
            self._work.put(("send", ask))

    def _on_change(self, ask: SessionAsk) -> None:
        if ask.state != "open" and not self._stop.is_set():
            self._work.put(("close", ask))

    def _sleep(self, delay: float) -> bool:
        """Wait `delay` seconds. Return True when stop ended the wait."""
        return self._stop.wait(delay)

    def _run(self) -> None:
        backoff = BACKOFF_START_S
        offset: int | None = None
        while not self._stop.is_set():
            self._drain()
            try:
                updates = self._client.get_updates(offset, POLL_TIMEOUT_S)
            except _FATAL as exc:
                self._fatal(exc)
                return
            except TelegramBotError:
                if self._sleep(backoff):
                    return
                backoff = min(backoff * 2, BACKOFF_MAX_S)
                continue
            backoff = BACKOFF_START_S
            for update in updates:
                update_id = update.get("update_id")
                if isinstance(update_id, int):
                    offset = update_id + 1
                self._guard(self._handle, update)
            self._drain()

    def _fatal(self, exc: TelegramBotError) -> None:
        if not self._dead:
            self._dead = True
            log.error(
                "Telegram relay stopped (HTTP %s)",
                exc.status_code,
                extra={"event": "telegram.relay.stopped", "status_code": exc.status_code},
            )
        self._stop.set()

    def _guard(self, call: Any, *args: Any) -> None:
        """Run one unit of work. A Bot API error stops the relay only when it is fatal."""
        try:
            call(*args)
        except _FATAL as exc:
            self._fatal(exc)
        except TelegramBotError as exc:
            log.warning(
                "Telegram call %s failed",
                exc.method,
                extra={"event": "telegram.relay.call_failed", "method": exc.method, "status_code": exc.status_code},
            )
        except Exception:  # one bad update must not end the relay
            log.warning("Telegram relay work failed", extra={"event": "telegram.relay.work_failed"}, exc_info=True)

    def _drain(self) -> None:
        while not self._stop.is_set():
            try:
                action, ask = self._work.get_nowait()
            except queue.Empty:
                return
            self._guard(self._send_ask if action == "send" else self._close_ask, ask)

    # Outbound

    def _send_ask(self, ask: SessionAsk) -> None:
        current = self._registry.get(ask.id)
        if current is None or current.state != "open" or ask.id in self._sent:
            return
        sent = _Sent(ask.id, ask.id[:8])
        self._sent[ask.id] = sent
        self._by_short[sent.short_id] = sent
        project = Path(ask.cwd).name or "session"
        prefix = [("💬 <b>Claude Code</b> in <code>" if ask.kind == "reply" else
                   "❓ <b>Claude Code</b> in <code>", False), (project, True), ("</code>", False)]
        if ask.kind == "reply":
            parts = prefix + [(" is waiting for your reply\n\n<blockquote expandable>", False),
                              (ask.message, True), ("</blockquote>", False)]
            self._send(sent, 0, _format(parts), None)
            self._send(sent, 1000, "Reply to this message to answer.", {"force_reply": True})
            return
        if ask.kind == "permission":
            parts = prefix + [(" requests permission\n\n<b>Tool:</b> ", False),
                              (ask.tool_name, True), ("\n", False), (ask.description, True),
                              ("\n\n<pre>", False), (ask.input_preview, True), ("</pre>", False)]
            markup = {"inline_keyboard": [[
                {"text": "Allow", "callback_data": f"p:{sent.short_id}:allow:0"},
                {"text": "Deny", "callback_data": f"p:{sent.short_id}:deny:0"},
            ]]}
            self._send(sent, 0, _format(parts), markup)
            return
        total = len(ask.questions)
        for index, question in enumerate(ask.questions):
            parts = list(prefix)
            if total > 1:
                parts.append((f"\n<i>Question {index + 1} of {total}</i>", False))
            parts.append(("\n\n", False))
            if question.get("header"):
                parts.extend([("<b>", False), (str(question["header"]), True), ("</b>\n", False)])
            parts.extend([(str(question["question"]), True), ("\n", False)])
            for option_index, option in enumerate(question["options"]):
                if option_index == 150:
                    parts.append((CUT_NOTE, False))
                    break
                parts.extend([("\n• <b>", False), (str(option["label"]), True), ("</b>", False)])
                if option.get("description"):
                    parts.extend([ (": ", False), (str(option["description"]), True)])
            if question.get("multiSelect"):
                parts.append(("\n\n<i>Select all that apply, then tap Done.</i>", False))
            self._send(sent, index, _format(parts), self._keyboard(sent, ask, index))

    def _send(self, sent: _Sent, index: int, text: str, markup: dict[str, Any] | None) -> None:
        result = self._client.send_message(self._user_id, text, markup, parse_mode="HTML").get("result")
        message_id = result.get("message_id") if isinstance(result, dict) else None
        if isinstance(message_id, int):
            sent.message_ids[index] = message_id
            if markup is not None and "force_reply" in markup:
                sent.prompts[message_id] = index

    def _keyboard(self, sent: _Sent, ask: SessionAsk, index: int) -> dict[str, Any]:
        question = ask.questions[index]
        multi = bool(question.get("multiSelect"))
        picked = sent.picks.get(index, set())
        rows: list[list[dict[str, str]]] = []
        for option_index, option in enumerate(question["options"]):
            label = str(option["label"])[:MAX_BUTTON_CHARS]
            if multi:
                label = ("[x] " if option_index in picked else "[ ] ") + label
            action = "t" if multi else "s"
            rows.append([{"text": label, "callback_data": f"{action}:{sent.short_id}:{index}:{option_index}"}])
        last = [{"text": "Other", "callback_data": f"o:{sent.short_id}:{index}:0"}]
        if multi:
            last.append({"text": "Done", "callback_data": f"d:{sent.short_id}:{index}:0"})
        rows.append(last)
        return {"inline_keyboard": rows}

    def _close_ask(self, ask: SessionAsk) -> None:
        sent = self._sent.pop(ask.id, None)
        if sent is None:
            return
        self._by_short.pop(sent.short_id, None)
        for index, message_id in sent.message_ids.items():
            if message_id in sent.prompts:
                continue
            self._guard(self._edit_closed, ask, message_id, index)

    def _edit_closed(self, ask: SessionAsk, message_id: int, index: int) -> None:
        self._client.edit_message_text(self._user_id, message_id, self._closed_text(ask, index), parse_mode="HTML")

    def _closed_text(self, ask: SessionAsk, index: int) -> str:
        if ask.kind == "permission":
            if ask.state == "answered":
                return f"✅ Permission {ask.verdict} in {'dashboard' if ask.source == 'dashboard' else 'Telegram'}"
            return "⏰ Expired" if ask.state == "expired" else "🚫 Closed"
        if ask.kind == "question":
            answer = ask.answers.get(str(ask.questions[index]["question"]), "")
            if ask.state == "answered":
                return _format([(f"✅ Answered in {'dashboard' if ask.source == 'dashboard' else 'Telegram'}: <b>", False), (answer, True), ("</b>", False)])
            return "⏰ Expired, answer in terminal" if ask.state == "expired" else "🚫 Closed"
        if ask.state == "answered":
            return "✅ Replied in dashboard" if ask.source == "dashboard" else "✅ Replied"
        if ask.state == "expired":
            return "⏰ Expired"
        replaced = any(
            other.kind == "reply" and other.session_id == ask.session_id for other in self._registry.open_asks()
        )
        return "🚫 Closed" if replaced else "⌨️ Answered in terminal"

    # Inbound

    def _handle(self, update: dict[str, Any]) -> None:
        callback = update.get("callback_query")
        message = update.get("message")
        if isinstance(callback, dict):
            self._on_callback(callback)
        elif isinstance(message, dict):
            self._on_message(message)

    def _from_owner(self, sender: Any, chat: Any) -> bool:
        """Accept only the configured user in a private chat."""
        return (
            isinstance(sender, dict)
            and sender.get("id") == self._user_id
            and isinstance(chat, dict)
            and chat.get("type") == "private"
            and chat.get("id") == self._user_id
        )

    def _on_callback(self, callback: dict[str, Any]) -> None:
        origin = callback.get("message")
        if not isinstance(origin, dict) or not self._from_owner(callback.get("from"), origin.get("chat")):
            return
        query_id, message_id = str(callback.get("id", "")), origin.get("message_id")
        if not isinstance(message_id, int):
            return
        parts = str(callback.get("data", "")).split(":")
        sent = self._by_short.get(parts[1]) if len(parts) == 4 else None
        ask = self._registry.get(sent.ask_id) if sent is not None else None
        if sent is None or ask is None or ask.state != "open":
            self._client.answer_callback_query(query_id, "Closed")
            self._client.edit_message_reply_markup(self._user_id, message_id)
            return
        if ask.kind == "permission":
            if parts[0] != "p" or parts[2] not in {"allow", "deny"} or parts[3] != "0" or sent.message_ids.get(0) != message_id:
                self._client.answer_callback_query(query_id, "Invalid")
                return
            try:
                self._registry.resolve_permission(ask.id, parts[2], "telegram")
            except (SessionAskClosed, KeyError):
                self._client.answer_callback_query(query_id, "Closed")
                self._client.edit_message_reply_markup(self._user_id, message_id)
            except SessionAskInvalid:
                self._client.answer_callback_query(query_id, "Invalid")
            else:
                self._client.answer_callback_query(query_id, "Saved")
                self._client.edit_message_reply_markup(self._user_id, message_id)
            return
        if ask.kind != "question":
            self._client.answer_callback_query(query_id, "Invalid")
            return
        try:
            action, question_index, option_index = parts[0], int(parts[2]), int(parts[3])
            question = ask.questions[question_index]
            options = question["options"]
            if action not in {"s", "t", "d", "o"} or question_index < 0 or (action in {"s", "t"} and not 0 <= option_index < len(options)):
                raise ValueError
        except (ValueError, IndexError):
            self._client.answer_callback_query(query_id, "Invalid")
            return
        if question_index in sent.draft:
            self._client.answer_callback_query(query_id, "Already answered")
            return
        if action == "o":
            self._client.answer_callback_query(query_id)
            prompt = "Reply to this message to answer."
            self._send(sent, 1000 + question_index, prompt, {"force_reply": True})
            sent.prompts[sent.message_ids[1000 + question_index]] = question_index
        elif action == "t":
            picks = sent.picks.setdefault(question_index, set())
            picks.symmetric_difference_update({option_index})
            self._client.answer_callback_query(query_id)
            self._client.edit_message_reply_markup(self._user_id, message_id, self._keyboard(sent, ask, question_index))
        elif action == "d" and not sent.picks.get(question_index):
            self._client.answer_callback_query(query_id, "Select an option first.")
        else:
            labels = self._picked_labels(sent, question, question_index) if action == "d" else [str(options[option_index]["label"])]
            sent.draft[question_index] = ", ".join(labels)
            self._client.answer_callback_query(query_id, "Saved")
            self._client.edit_message_reply_markup(self._user_id, message_id)
            self._commit(sent, ask)

    @staticmethod
    def _picked_labels(sent: _Sent, question: dict[str, Any], index: int) -> list[str]:
        return [str(option["label"]) for i, option in enumerate(question["options"]) if i in sent.picks.get(index, set())]

    def _on_message(self, message: dict[str, Any]) -> None:
        if not self._from_owner(message.get("from"), message.get("chat")):
            return
        text, target = message.get("text"), message.get("reply_to_message")
        target_id = target.get("message_id") if isinstance(target, dict) else None
        if not isinstance(text, str) or not isinstance(target_id, int):
            return
        sent = next((item for item in self._sent.values() if target_id in item.prompts), None)
        if sent is None:
            return
        ask = self._registry.get(sent.ask_id)
        if ask is None or ask.state != "open":
            self._client.send_message(self._user_id, "🚫 Closed", parse_mode="HTML")
            return
        index = sent.prompts[target_id]
        if ask.kind == "reply":
            try:
                self._registry.send_reply(ask.id, text, "telegram")
            except SessionAskClosed:
                self._client.send_message(self._user_id, "🚫 Closed", parse_mode="HTML")
            except SessionAskInvalid as exc:
                self._client.send_message(self._user_id, _format([(str(exc), True)]), parse_mode="HTML")
            return
        if not text.strip() or len(text) > MAX_ANSWER_LENGTH:
            self._client.send_message(self._user_id, f"Send 1 to {MAX_ANSWER_LENGTH} characters.", parse_mode="HTML")
            return
        question = ask.questions[index]
        sent.draft[index] = ", ".join([*self._picked_labels(sent, question, index), text])
        message_id = sent.message_ids.get(index)
        if message_id is not None:
            self._client.edit_message_reply_markup(self._user_id, message_id)
        self._commit(sent, ask)

    def _commit(self, sent: _Sent, ask: SessionAsk) -> None:
        """Commit all answers in one step once every question has one."""
        if len(sent.draft) < len(ask.questions):
            return
        answers = {str(question["question"]): sent.draft[i] for i, question in enumerate(ask.questions)}
        try:
            self._registry.answer(ask.id, answers, "telegram")
        except SessionAskClosed:
            self._client.send_message(self._user_id, "🚫 Closed", parse_mode="HTML")
        except SessionAskInvalid as exc:
            log.warning("Telegram answer rejected", extra={"event": "telegram.relay.answer_rejected"})
            self._client.send_message(self._user_id, _format([(str(exc), True)]), parse_mode="HTML")
