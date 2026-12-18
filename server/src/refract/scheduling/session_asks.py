"""In-memory registry of Claude Code session questions and reply requests."""

from __future__ import annotations

import asyncio
import secrets
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any, Literal

from refract.logging_setup import get_logger
from refract.scheduling.hub import Hub, call_soon_safely

log = get_logger("session_asks")

SessionAskKind = Literal["question", "reply", "permission"]
SessionAskState = Literal["open", "answered", "closed", "expired"]
AnswerSource = Literal["dashboard", "telegram"]

MAX_ANSWER_LENGTH = 8192
LEASE_S = 60.0
REPLY_DEADLINE_S = 3540.0
REPLY_NOTIFY_DELAY_S = 120.0
# Finished asks stay readable for a short time so a late `get` still sees the final state.
FINISHED_RETENTION_S = 300.0
# A session's latest input prompt_id is kept this long after its last ask is gone.
INPUT_PROMPT_RETENTION_S = 3600.0


@dataclass(slots=True)
class SessionAsk:
    id: str
    kind: SessionAskKind
    session_id: str
    cwd: str
    questions: list[dict[str, Any]]
    message: str
    created_at: float
    deadline: float
    lease_until: float
    state: SessionAskState = "open"
    answers: dict[str, str] = field(default_factory=dict)
    reply: str = ""
    source: AnswerSource | None = None
    notified: bool = False
    request_id: str = ""
    tool_name: str = ""
    description: str = ""
    input_preview: str = ""
    verdict: str | None = None


class SessionAskClosed(Exception):
    """Raised when an ask is no longer open."""


class SessionAskInvalid(Exception):
    """Raised when an answer or reply does not fit the ask."""


class SessionAskRegistry:
    """Thread-safe store of open session asks. The first answer wins.

    One lock guards every state change. It is never held while a caller awaits, and listeners,
    waiters, and hub signals run after it is released.
    """

    def __init__(self, hub: Hub, *, timeout_s: int, clock: Callable[[], float] = time.monotonic) -> None:
        self._hub = hub
        self._timeout_s = timeout_s
        self._clock = clock
        self._lock = threading.Lock()
        self._asks: dict[str, SessionAsk] = {}
        self._finished_at: dict[str, float] = {}
        # Latest input prompt_id of each session and when it was recorded, on the registry clock.
        self._input_prompt: dict[str, tuple[str, float]] = {}
        self._waiters: dict[str, list[tuple[asyncio.AbstractEventLoop, asyncio.Event]]] = {}
        self._listeners: list[Callable[[SessionAsk], None]] = []

    def create_question(self, *, session_id: str, cwd: str, questions: list[dict[str, Any]]) -> SessionAsk:
        with self._lock:
            ask = self._add("question", session_id, cwd, questions, "", float(self._timeout_s))
        self._emit(ask)
        return ask

    def create_permission(
        self, *, session_id: str, cwd: str, request_id: str, tool_name: str,
        description: str, input_preview: str,
    ) -> SessionAsk:
        with self._lock:
            ask = self._add("permission", session_id, cwd, [], "", float(self._timeout_s))
            ask.request_id = request_id
            ask.tool_name = tool_name
            ask.description = description
            ask.input_preview = input_preview
        self._emit(ask)
        return ask

    def create_reply(
        self, *, session_id: str, cwd: str, message: str, prompt_id: str | None = None
    ) -> SessionAsk:
        """Open a reply request. An older open reply request of the same session closes.

        A request whose `prompt_id` differs from the latest input prompt_id of its session comes
        from a turn that the user already continued, so it is created closed.
        """
        with self._lock:
            latest = self._input_prompt.get(session_id)
            stale = prompt_id is not None and latest is not None and latest[0] != prompt_id
            replaced = [] if stale else [
                ask for ask in self._asks.values()
                if ask.kind == "reply" and ask.session_id == session_id and ask.state == "open"
            ]
            for old in replaced:
                self._finish(old, "closed")
            ask = self._add("reply", session_id, cwd, [], message, REPLY_DEADLINE_S)
            if stale:
                self._finish(ask, "closed")
        for old in replaced:
            self._emit(old)
        self._emit(ask)
        return ask

    def _add(
        self,
        kind: SessionAskKind,
        session_id: str,
        cwd: str,
        questions: list[dict[str, Any]],
        message: str,
        deadline_s: float,
    ) -> SessionAsk:
        """Store a new open ask. The caller holds the lock."""
        now = self._clock()
        ask = SessionAsk(
            id=secrets.token_urlsafe(12),
            kind=kind,
            session_id=session_id,
            cwd=cwd,
            questions=questions,
            message=message,
            created_at=now,
            deadline=now + deadline_s,
            lease_until=now + LEASE_S,
        )
        self._asks[ask.id] = ask
        return ask

    async def wait(self, ask_id: str, timeout_s: float) -> SessionAsk:
        """Renew the lease, then wait up to `timeout_s` for the ask to leave the open state."""
        event = asyncio.Event()
        waiter = (asyncio.get_running_loop(), event)
        with self._lock:
            ask = self._require(ask_id)
            if ask.state != "open":
                return ask
            ask.lease_until = self._clock() + LEASE_S
            self._waiters.setdefault(ask_id, []).append(waiter)
        try:
            await asyncio.wait_for(event.wait(), timeout_s)
        except TimeoutError:
            pass
        finally:
            with self._lock:
                waiters = self._waiters.get(ask_id, [])
                if waiter in waiters:
                    waiters.remove(waiter)
                if not waiters:
                    self._waiters.pop(ask_id, None)
                if ask.state == "open":
                    ask.lease_until = self._clock() + LEASE_S
        return ask

    def answer(self, ask_id: str, answers: dict[str, str], source: AnswerSource) -> SessionAsk:
        """Accept a full answer set for a tool question.

        A value is a label, a ", "-join of labels, or free text for "Other". Any non-empty value
        up to 8192 characters is valid, so the registry does not tell labels from free text.
        """
        with self._lock:
            ask = self._require_open(ask_id)
            if ask.kind != "question":
                raise SessionAskInvalid("This ask takes a reply, not answers.")
            expected = {str(item["question"]) for item in ask.questions}
            if set(answers) != expected:
                raise SessionAskInvalid("Answer every question once and no other.")
            for question, value in answers.items():
                if not value.strip():
                    raise SessionAskInvalid(f"The answer to {question!r} is empty.")
                if len(value) > MAX_ANSWER_LENGTH:
                    raise SessionAskInvalid(f"The answer to {question!r} is longer than {MAX_ANSWER_LENGTH} characters.")
            ask.answers = dict(answers)
            ask.source = source
            self._finish(ask, "answered")
        self._emit(ask)
        return ask

    def send_reply(self, ask_id: str, text: str, source: AnswerSource) -> SessionAsk:
        with self._lock:
            ask = self._require_open(ask_id)
            if ask.kind != "reply":
                raise SessionAskInvalid("This ask takes answers, not a reply.")
            if not text.strip():
                raise SessionAskInvalid("The reply is empty.")
            if len(text) > MAX_ANSWER_LENGTH:
                raise SessionAskInvalid(f"The reply is longer than {MAX_ANSWER_LENGTH} characters.")
            ask.reply = text
            ask.source = source
            self._finish(ask, "answered")
        self._emit(ask)
        return ask

    def resolve_permission(self, ask_id: str, verdict: str, source: AnswerSource) -> SessionAsk:
        with self._lock:
            ask = self._require_open(ask_id)
            if ask.kind != "permission" or verdict not in {"allow", "deny"}:
                raise SessionAskInvalid("Invalid permission verdict.")
            ask.verdict = verdict
            ask.source = source
            self._finish(ask, "answered")
        self._emit(ask)
        return ask

    def close_session(self, session_id: str, prompt_id: str | None = None) -> list[SessionAsk]:
        """Close the open asks of a session. A `prompt_id` is recorded as its latest input prompt_id."""
        with self._lock:
            if prompt_id is not None:
                self._input_prompt[session_id] = (prompt_id, self._clock())
            closed = [ask for ask in self._asks.values() if ask.session_id == session_id and ask.state == "open"]
            for ask in closed:
                self._finish(ask, "closed")
        for ask in closed:
            self._emit(ask)
        return closed

    def utc_iso(self, moment: float) -> str:
        """Convert a time on the registry clock to an ISO 8601 UTC string."""
        return (datetime.now(UTC) - timedelta(seconds=self._clock() - moment)).isoformat()

    def get(self, ask_id: str) -> SessionAsk | None:
        with self._lock:
            return self._asks.get(ask_id)

    def open_asks(self) -> list[SessionAsk]:
        with self._lock:
            return [ask for ask in self._asks.values() if ask.state == "open"]

    def sweep(self) -> tuple[list[SessionAsk], list[SessionAsk]]:
        """Close asks past their deadline or lease, then list the asks that are due for notification.

        An ask with an active `wait` keeps its lease until the wait ends.

        A tool question is due at once. A reply request is due after 120 s. Each ask is due once.
        """
        ended: list[SessionAsk] = []
        due: list[SessionAsk] = []
        with self._lock:
            now = self._clock()
            for ask in self._asks.values():
                if ask.state != "open":
                    continue
                if now >= ask.deadline:
                    self._finish(ask, "expired")
                    ended.append(ask)
                elif now >= ask.lease_until and not self._waiters.get(ask.id):
                    self._finish(ask, "closed")
                    ended.append(ask)
                elif not ask.notified and (ask.kind != "reply" or now - ask.created_at >= REPLY_NOTIFY_DELAY_S):
                    ask.notified = True
                    due.append(ask)
            live = {ask.session_id for ask in self._asks.values()}
            for session_id in [
                i for i, (_, at) in self._input_prompt.items() if i not in live and now - at > INPUT_PROMPT_RETENTION_S
            ]:
                del self._input_prompt[session_id]
            for ask_id in [i for i, at in self._finished_at.items() if now - at >= FINISHED_RETENTION_S]:
                del self._finished_at[ask_id]
                del self._asks[ask_id]
        for ask in ended:
            self._emit(ask)
        return ended, due

    def add_listener(self, listener: Callable[[SessionAsk], None]) -> None:
        with self._lock:
            self._listeners.append(listener)

    def _require(self, ask_id: str) -> SessionAsk:
        ask = self._asks.get(ask_id)
        if ask is None:
            raise KeyError(ask_id)
        return ask

    def _require_open(self, ask_id: str) -> SessionAsk:
        ask = self._require(ask_id)
        if ask.state != "open":
            raise SessionAskClosed(ask_id)
        return ask

    def _finish(self, ask: SessionAsk, state: SessionAskState) -> None:
        """Set a final state. The caller holds the lock and calls `_emit` after it releases."""
        ask.state = state
        self._finished_at[ask.id] = self._clock()

    def _emit(self, ask: SessionAsk) -> None:
        with self._lock:
            waiters = list(self._waiters.get(ask.id, [])) if ask.state != "open" else []
            listeners = list(self._listeners)
        self._hub.publish("", "session_question")
        for loop, event in waiters:
            call_soon_safely(loop, event.set)
        for listener in listeners:
            try:
                listener(ask)
            except Exception:
                log.warning("Session ask listener failed", extra={"event": "session_ask.listener_failed"}, exc_info=True)
