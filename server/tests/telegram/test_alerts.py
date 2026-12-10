"""Tests for the Telegram alert worker."""

from __future__ import annotations

import http.client
import json
import logging
import socket
import threading
import time
from collections import deque
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import urlsplit

import pytest

from refract import daemon_control
from refract.config.models import TelegramConfig
from refract.daemon_client import ApiError, DaemonUnavailable
from refract.telegram import (
    MAX_SEEN_KEYS,
    AlertWorker,
    TelegramBotClient,
    TelegramBotError,
    TelegramForbiddenError,
)
from refract.telegram.gateway import _GatewayDaemonClient

TEST_TOKEN = "987654:SECRET-ALERT-TOKEN"
ALLOWED_USER_ID = 555123456
OLD_TS = "2020-01-01T00:00:00+00:00"
NEW_TS = "2099-01-01T00:00:00+00:00"
DEFAULT_CONFIG = TelegramConfig(
    user_id=ALLOWED_USER_ID,
    public_url="https://mini.example.com",
)


@dataclass(slots=True)
class SentMessage:
    chat_id: int
    text: str
    button_text: str
    button_url: str


class FakeBotClient:
    """In-memory send-only Telegram bot client for worker unit tests."""

    def __init__(
        self,
        *,
        on_send: Callable[[SentMessage], None] | None = None,
    ) -> None:
        self.messages: list[SentMessage] = []
        self.calls: int = 0
        self._on_send = on_send
        self._lock = threading.Lock()

    def send_message(
        self,
        chat_id: int,
        text: str,
        button_text: str,
        button_url: str,
    ) -> dict[str, Any]:
        msg = SentMessage(
            chat_id=chat_id,
            text=text,
            button_text=button_text,
            button_url=button_url,
        )
        with self._lock:
            self.calls += 1
        if self._on_send is not None:
            self._on_send(msg)
        with self._lock:
            self.messages.append(msg)
        return {"ok": True, "result": {"message_id": len(self.messages)}}


def _job_detail(
    job_id: str,
    *,
    state: str = "failed",
    agent: str | None = "worker-implement",
    target: str | None = "codex-primary",
    failure_kind: str | None = "target_fatal",
    project_root: str | None = "/home/operator/private-workspace/my-repo",
    prompt: str = "SECRET-PROMPT-DO-NOT-LEAK",
    result_text: str = "SECRET-RESULT-DO-NOT-LEAK",
    result_error: str = "SECRET-ERROR-TRACEBACK",
    pending_question: dict[str, str] | None = None,
    finished_at: str | None = NEW_TS,
    updated_at: str | None = NEW_TS,
) -> dict[str, Any]:
    return {
        "id": job_id,
        "state": state,
        "agent": agent,
        "target": target,
        "failure_kind": failure_kind,
        "project_root": project_root,
        "prompt": prompt,
        "finished_at": finished_at,
        "updated_at": updated_at,
        "result": {
            "text": result_text,
            "error": result_error,
            "failure_kind": failure_kind,
            "model": "gpt-5",
            "duration_ms": 1200,
            "tokens": {},
        },
        "pending_question": pending_question,
    }


def _job_summary(
    detail: dict[str, Any],
    *,
    include_finished_at: bool = False,
) -> dict[str, Any]:
    summary: dict[str, Any] = {
        "id": detail["id"],
        "state": detail["state"],
        "agent": detail["agent"],
        "target": detail["target"],
        "failure_kind": detail["failure_kind"],
        "project_root": detail["project_root"],
        "updated_at": detail.get("updated_at"),
    }
    if include_finished_at:
        summary["finished_at"] = detail.get("finished_at")
    return summary


StreamStep = list[dict[str, Any]] | Callable[[threading.Event], Iterator[dict[str, Any]]] | Exception


class FakeDaemonClient:
    """Deterministic fake daemon client for AlertWorker tests."""

    def __init__(
        self,
        *,
        streams: list[StreamStep] | None = None,
        failed_jobs: list[dict[str, Any]] | None = None,
        live_rows: list[dict[str, Any]] | None = None,
        details: dict[str, dict[str, Any] | list[dict[str, Any]]] | None = None,
        on_exhausted: Callable[[], None] | None = None,
    ) -> None:
        self._streams: deque[StreamStep] = deque(streams or [])
        self.failed_jobs: list[dict[str, Any]] = list(failed_jobs or [])
        self.live_rows: list[dict[str, Any]] = list(live_rows or [])
        self._details: dict[str, Any] = dict(details or {})
        self._on_exhausted = on_exhausted
        self.jobs_calls: int = 0
        self.live_calls: int = 0
        self.job_calls: list[str] = []
        self.events_calls: int = 0
        self.drained = threading.Event()

    def jobs(self, **filters: str | int | None) -> dict[str, Any]:
        self.jobs_calls += 1
        state = filters.get("state")
        if state == "failed":
            return {"jobs": list(self.failed_jobs), "next_cursor": None}
        return {"jobs": [], "next_cursor": None}

    def live(self) -> dict[str, Any]:
        self.live_calls += 1
        return {"jobs": list(self.live_rows)}

    def job(self, job_id: str) -> dict[str, Any]:
        self.job_calls.append(job_id)
        entry = self._details.get(job_id)
        if entry is None:
            raise ApiError(404, "unknown_job", f"Job {job_id} not found")
        if isinstance(entry, list):
            if len(entry) > 1:
                return entry.pop(0)
            return entry[0]
        return entry

    def events(self, stop: threading.Event) -> Iterator[dict[str, Any]]:
        self.events_calls += 1
        if not self._streams:
            self.drained.set()
            if self._on_exhausted is not None:
                self._on_exhausted()
            stop.wait(timeout=5.0)
            return
        step = self._streams.popleft()
        if isinstance(step, Exception):
            raise step
        if callable(step):
            yield from step(stop)
            return
        for frame in step:
            if stop.is_set():
                return
            yield frame
        if not self._streams:
            self.drained.set()
            if self._on_exhausted is not None:
                self._on_exhausted()
            stop.wait(timeout=5.0)


def _run_until_drained(worker: AlertWorker, daemon: FakeDaemonClient) -> None:
    with worker:
        assert daemon.drained.wait(timeout=2.0), "AlertWorker did not drain fake event stream"


def test_failed_job_terminal_event_sends_one_metadata_alert() -> None:
    detail = _job_detail("job-fail-1")
    daemon = FakeDaemonClient(
        streams=[[{"job_id": "job-fail-1", "kind": "terminal"}]],
        details={"job-fail-1": detail},
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert len(bot.messages) == 1
    sent = bot.messages[0]
    assert sent.chat_id == ALLOWED_USER_ID
    assert sent.button_text == "Open job"
    assert sent.button_url == "https://mini.example.com/miniapp/jobs/job-fail-1"
    lines = sent.text.splitlines()
    assert lines[0] == "Refract job failed"
    assert "job-fail-1" in sent.text
    assert "failed" in sent.text
    assert "worker-implement" in sent.text
    assert "codex-primary" in sent.text
    assert "target_fatal" in sent.text
    assert "my-repo" in sent.text
    assert "/home/operator/private-workspace" not in sent.text
    assert "SECRET-PROMPT-DO-NOT-LEAK" not in sent.text
    assert "SECRET-RESULT-DO-NOT-LEAK" not in sent.text
    assert "SECRET-ERROR-TRACEBACK" not in sent.text


def test_button_url_encodes_job_id_as_path_segment() -> None:
    job_id = "job/with space?a=1#frag"
    daemon = FakeDaemonClient(
        streams=[[{"job_id": job_id, "kind": "terminal"}]],
        details={job_id: _job_detail(job_id, project_root=r"C:\Users\dev\win-repo\\")},
    )
    bot = FakeBotClient()
    config = TelegramConfig(user_id=ALLOWED_USER_ID, public_url="https://mini.example.com/")
    worker = AlertWorker(config, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert len(bot.messages) == 1
    assert (
        bot.messages[0].button_url
        == "https://mini.example.com/miniapp/jobs/job%2Fwith%20space%3Fa%3D1%23frag"
    )
    assert "win-repo" in bot.messages[0].text
    assert r"C:\Users\dev" not in bot.messages[0].text


@pytest.mark.parametrize(
    "terminal_state",
    ["succeeded", "cancelled", "interrupted"],
    ids=["succeeded", "cancelled", "interrupted"],
)
def test_non_failed_terminal_states_send_no_alert(terminal_state: str) -> None:
    sleeps: list[float] = []
    daemon = FakeDaemonClient(
        streams=[[{"job_id": "job-ok", "kind": "terminal"}]],
        details={"job-ok": _job_detail("job-ok", state=terminal_state, failure_kind=None)},
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=sleeps.append)

    _run_until_drained(worker, daemon)

    assert bot.messages == []
    assert sleeps == []


@pytest.mark.parametrize(
    ("second_state", "expected_alerts"),
    [("failed", 1), ("succeeded", 0), ("running", 0)],
    ids=["becomes-failed", "becomes-succeeded", "stays-running"],
)
def test_terminal_rechecks_once_after_one_second_when_not_yet_terminal(
    second_state: str,
    expected_alerts: int,
) -> None:
    sleeps: list[float] = []
    daemon = FakeDaemonClient(
        streams=[[{"job_id": "job-race", "kind": "terminal"}]],
        details={
            "job-race": [
                _job_detail("job-race", state="running", failure_kind=None),
                _job_detail("job-race", state=second_state),
            ]
        },
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=sleeps.append)

    _run_until_drained(worker, daemon)

    assert sleeps == [1.0]
    assert len(bot.messages) == expected_alerts
    assert daemon.job_calls == ["job-race", "job-race"]


def test_question_event_sends_one_metadata_alert_without_question_text() -> None:
    detail_q1 = _job_detail(
        "job-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-1", "text": "SECRET-QUESTION-TEXT"},
    )
    detail_q2 = _job_detail(
        "job-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-2", "text": "ANOTHER-SECRET-QUESTION"},
    )
    detail_none = _job_detail("job-q", state="running", failure_kind=None, pending_question=None)
    daemon = FakeDaemonClient(
        streams=[
            [
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "job-q", "kind": "question"},
            ]
        ],
        details={"job-q": [detail_q1, detail_q1, detail_none, detail_q2]},
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert len(bot.messages) == 2
    first = bot.messages[0]
    assert first.chat_id == ALLOWED_USER_ID
    assert first.text.splitlines()[0] == "Refract worker asked a question"
    assert first.button_url == "https://mini.example.com/miniapp/jobs/job-q"
    assert "job-q" in first.text
    assert "worker-implement" in first.text
    assert "codex-primary" in first.text
    assert "my-repo" in first.text
    for message in bot.messages:
        assert "SECRET-QUESTION-TEXT" not in message.text
        assert "ANOTHER-SECRET-QUESTION" not in message.text
        assert "SECRET-PROMPT-DO-NOT-LEAK" not in message.text
        assert "SECRET-RESULT-DO-NOT-LEAK" not in message.text


def test_repeated_terminal_and_resync_still_send_one_alert_and_alert_new_resync_items() -> None:
    fail_1 = _job_detail("job-f1")
    fail_2 = _job_detail("job-f2")
    q_1 = _job_detail(
        "job-q1",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-1", "text": "SECRET-Q1"},
    )
    q_2 = _job_detail(
        "job-q2",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-2", "text": "SECRET-Q2"},
    )

    daemon = FakeDaemonClient(
        details={
            "job-f1": fail_1,
            "job-f2": fail_2,
            "job-q1": q_1,
            "job-q2": q_2,
        }
    )

    def stream(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        yield {"job_id": "job-f1", "kind": "terminal"}
        yield {"job_id": "job-f1", "kind": "terminal"}
        yield {"job_id": "job-q1", "kind": "question"}
        daemon.failed_jobs = [_job_summary(fail_1), _job_summary(fail_2)]
        daemon.live_rows = [
            {"id": "job-q1", "pending_question": True},
            {"id": "job-q2", "pending_question": True},
        ]
        yield {"job_id": "", "kind": "resync"}
        yield {"job_id": "", "kind": "resync"}

    daemon._streams.append(stream)
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert len(bot.messages) == 4
    urls = [m.button_url for m in bot.messages]
    assert urls == [
        "https://mini.example.com/miniapp/jobs/job-f1",
        "https://mini.example.com/miniapp/jobs/job-q1",
        "https://mini.example.com/miniapp/jobs/job-f2",
        "https://mini.example.com/miniapp/jobs/job-q2",
    ]


def _total_retained_keys(worker: AlertWorker) -> int:
    total = 0
    for value in worker.__dict__.values():
        if isinstance(value, (dict, set, frozenset, list, deque)):
            total += len(value)
    return total


def test_seeded_failed_jobs_and_pending_questions_send_no_alerts() -> None:
    old_fail = _job_detail("old-fail", finished_at=OLD_TS, updated_at=OLD_TS)
    old_q = _job_detail(
        "old-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-old", "text": "OLD-SECRET"},
    )
    new_fail = _job_detail("new-fail")
    daemon = FakeDaemonClient(
        failed_jobs=[_job_summary(old_fail)],
        live_rows=[
            {"id": "old-q", "pending_question": True},
            {"id": "running-no-q", "pending_question": False},
        ],
        details={"old-fail": old_fail, "old-q": old_q, "new-fail": new_fail},
        streams=[
            [
                {"job_id": "", "kind": "resync"},
                {"job_id": "new-fail", "kind": "terminal"},
            ]
        ],
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert len(bot.messages) == 1
    assert bot.messages[0].button_url == "https://mini.example.com/miniapp/jobs/new-fail"


def test_first_subscription_scans_eligible_failures_without_alerting_old_ones() -> None:
    watermark = datetime(2026, 12, 9, 7, 0, 0, tzinfo=UTC)
    before_ts = "2026-12-09T06:59:59+00:00"
    at_ts = "2026-12-09T07:00:00+00:00"

    old_fail = _job_detail("old-fail", finished_at=before_ts, updated_at=before_ts)
    eligible_fail = _job_detail("eligible-fail", finished_at=at_ts, updated_at=at_ts)

    startup_daemon = FakeDaemonClient(
        failed_jobs=[_job_summary(old_fail), _job_summary(eligible_fail)],
        details={"old-fail": old_fail, "eligible-fail": eligible_fail},
        streams=[[]],
    )
    startup_bot = FakeBotClient()
    startup_worker = AlertWorker(
        DEFAULT_CONFIG,
        startup_bot,
        daemon=startup_daemon,
        sleep=lambda _s: None,
        now=lambda: watermark,
    )
    _run_until_drained(startup_worker, startup_daemon)
    assert [m.button_url.rsplit("/", 1)[-1] for m in startup_bot.messages] == ["eligible-fail"]


def test_live_question_frame_suppresses_initial_pending_question_but_alerts_new_question_id() -> None:
    initial_q = _job_detail(
        "job-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-initial", "text": "SECRET-INITIAL-Q"},
    )
    new_q = _job_detail(
        "job-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-new", "text": "SECRET-NEW-Q"},
    )
    daemon = FakeDaemonClient(
        live_rows=[{"id": "job-q", "pending_question": True}],
        details={"job-q": [initial_q, initial_q, new_q, new_q]},
        streams=[
            [
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "job-q", "kind": "question"},
                {"job_id": "", "kind": "resync"},
            ]
        ],
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)
    _run_until_drained(worker, daemon)

    assert [m.button_url.rsplit("/", 1)[-1] for m in bot.messages] == ["job-q"]
    assert bot.messages[0].text.splitlines()[0] == "Refract worker asked a question"
    assert "SECRET-INITIAL-Q" not in bot.messages[0].text
    assert "SECRET-NEW-Q" not in bot.messages[0].text


def test_seen_keys_evict_oldest_first_and_stay_at_or_below_ten_thousand() -> None:
    small_details = {f"j-{i}": _job_detail(f"j-{i}") for i in range(4)}
    small_daemon = FakeDaemonClient(
        details=small_details,
        streams=[
            [
                {"job_id": "j-0", "kind": "terminal"},
                {"job_id": "j-1", "kind": "terminal"},
                {"job_id": "j-2", "kind": "terminal"},
                {"job_id": "j-3", "kind": "terminal"},  # evicts j-0
                {"job_id": "j-2", "kind": "terminal"},  # still seen -> skipped
                {"job_id": "j-0", "kind": "terminal"},  # evicted -> alerted again
            ]
        ],
    )
    small_bot = FakeBotClient()
    small_worker = AlertWorker(
        DEFAULT_CONFIG,
        small_bot,
        daemon=small_daemon,
        sleep=lambda _s: None,
        max_seen_keys=3,
    )
    _run_until_drained(small_worker, small_daemon)

    assert small_worker.seen_count == 3
    assert [m.button_url.rsplit("/", 1)[-1] for m in small_bot.messages] == [
        "j-0",
        "j-1",
        "j-2",
        "j-3",
        "j-0",
    ]

    assert MAX_SEEN_KEYS == 10_000
    bulk_count = MAX_SEEN_KEYS + 5
    bulk_old_failed = [
        _job_summary(_job_detail(f"bulk-old-{i}", finished_at=OLD_TS, updated_at=OLD_TS))
        for i in range(bulk_count)
    ]
    bulk_new = _job_detail("bulk-new")
    bulk_daemon = FakeDaemonClient(
        failed_jobs=[*bulk_old_failed, _job_summary(bulk_new)],
        details={"bulk-new": bulk_new},
        streams=[
            [
                {"job_id": "", "kind": "resync"},
                {"job_id": "bulk-new", "kind": "terminal"},
                {"job_id": "", "kind": "resync"},
            ]
        ],
    )
    bulk_bot = FakeBotClient()
    bulk_worker = AlertWorker(DEFAULT_CONFIG, bulk_bot, daemon=bulk_daemon, sleep=lambda _s: None)
    _run_until_drained(bulk_worker, bulk_daemon)

    assert bulk_worker.seen_count == 1
    assert _total_retained_keys(bulk_worker) <= MAX_SEEN_KEYS
    assert [m.button_url.rsplit("/", 1)[-1] for m in bulk_bot.messages] == ["bulk-new"]

    # More than MAX_SEEN_KEYS alerted failures still cap the dedupe cache at MAX_SEEN_KEYS.
    cap_worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient(), daemon=FakeDaemonClient())
    for i in range(MAX_SEEN_KEYS + 5):
        cap_worker._remember(("failed", f"alerted-{i}"))
    assert cap_worker.seen_count == MAX_SEEN_KEYS
    assert _total_retained_keys(cap_worker) <= MAX_SEEN_KEYS


def test_forbidden_403_logs_once_and_drops_alert_marking_key_seen(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)

    def raise_403(_msg: SentMessage) -> None:
        raise TelegramForbiddenError("Forbidden", method="sendMessage", status_code=403)

    daemon = FakeDaemonClient(
        details={"f-1": _job_detail("f-1"), "f-2": _job_detail("f-2")},
        streams=[
            [
                {"job_id": "f-1", "kind": "terminal"},
                {"job_id": "f-2", "kind": "terminal"},
                {"job_id": "f-1", "kind": "terminal"},
            ]
        ],
    )
    bot = FakeBotClient(on_send=raise_403)
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        _run_until_drained(worker, daemon)

    assert bot.calls == 2
    assert bot.messages == []
    all_403_warnings = [
        r
        for r in caplog.records
        if r.levelno >= logging.WARNING
        and (
            "403" in r.getMessage()
            or "forbidden" in r.getMessage().lower()
            or getattr(r, "status_code", None) == 403
            or "forbidden" in str(getattr(r, "event", "")).lower()
        )
    ]
    assert len(all_403_warnings) == 1
    assert getattr(all_403_warnings[0], "event", None) == "telegram.alerts.forbidden"
    assert "Start" in all_403_warnings[0].getMessage()


def test_bot_error_logs_and_drops_alert_marking_key_seen(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)

    def raise_error(_msg: SentMessage) -> None:
        raise TelegramBotError("Network failed", method="sendMessage", status_code=None)

    daemon = FakeDaemonClient(
        details={"f-err": _job_detail("f-err")},
        streams=[
            [
                {"job_id": "f-err", "kind": "terminal"},
                {"job_id": "f-err", "kind": "terminal"},
            ]
        ],
    )
    bot = FakeBotClient(on_send=raise_error)
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        _run_until_drained(worker, daemon)

    assert bot.calls == 1
    assert bot.messages == []
    error_records = [
        r for r in caplog.records if getattr(r, "event", None) == "telegram.alerts.send_failed"
    ]
    assert len(error_records) == 1


def test_reconnect_backoff_doubles_to_thirty_seconds_and_resets_after_connect() -> None:
    sleeps: list[float] = []

    def one_frame_then_drop(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        yield {"job_id": "ignored", "kind": "running"}
        raise DaemonUnavailable("dropped after connect")

    daemon = FakeDaemonClient(
        streams=[
            DaemonUnavailable("down 1"),
            DaemonUnavailable("down 2"),
            DaemonUnavailable("down 3"),
            DaemonUnavailable("down 4"),
            DaemonUnavailable("down 5"),
            DaemonUnavailable("down 6"),
            DaemonUnavailable("down 7"),
            one_frame_then_drop,
            DaemonUnavailable("down after reset"),
            [],
        ]
    )
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=sleeps.append)

    _run_until_drained(worker, daemon)

    assert sleeps == [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0, 1.0, 2.0]


def test_reconnect_rescans_and_alerts_only_for_unseen_keys() -> None:
    seen_fail = _job_detail("already-seen", finished_at=OLD_TS, updated_at=OLD_TS)
    missed_fail = _job_detail("missed-fail")
    missed_q = _job_detail(
        "missed-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-missed", "text": "SECRET-MISSED-Q"},
    )
    daemon = FakeDaemonClient(
        failed_jobs=[_job_summary(seen_fail)],
        details={
            "already-seen": seen_fail,
            "missed-fail": missed_fail,
            "missed-q": missed_q,
        },
    )

    def first_stream(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        daemon.failed_jobs = [_job_summary(seen_fail), _job_summary(missed_fail)]
        daemon.live_rows = [{"id": "missed-q", "pending_question": True}]
        raise DaemonUnavailable("temporary outage")
        yield  # pragma: no cover

    daemon._streams.append(first_stream)
    daemon._streams.append([])
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)

    _run_until_drained(worker, daemon)

    assert [m.button_url for m in bot.messages] == [
        "https://mini.example.com/miniapp/jobs/missed-fail",
        "https://mini.example.com/miniapp/jobs/missed-q",
    ]
    assert "SECRET-MISSED-Q" not in bot.messages[1].text


def test_default_daemon_client_reuses_gateway_client_without_reading_token(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def forbid_token_read() -> None:
        raise AssertionError("AlertWorker must never call read_daemon_file")

    called = False

    def fake_endpoint() -> tuple[str, int] | None:
        nonlocal called
        called = True
        return None

    monkeypatch.setattr(daemon_control, "read_daemon_file", forbid_token_read)
    monkeypatch.setattr(daemon_control, "read_daemon_endpoint", fake_endpoint)

    worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient())
    assert isinstance(worker._daemon, _GatewayDaemonClient)
    assert worker._daemon.endpoint() is None
    assert called


@contextmanager
def _fake_bot_api_server(
    handler_fn: Callable[[int, dict[str, Any]], tuple[int, dict[str, Any]]],
    monkeypatch: pytest.MonkeyPatch,
) -> Iterator[tuple[str, list[dict[str, Any]]]]:
    for key in ("HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)

    lock = threading.Lock()
    requests: list[dict[str, Any]] = []
    attempts = 0

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            nonlocal attempts
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b"{}"
            body = json.loads(raw.decode("utf-8"))
            with lock:
                attempts += 1
                current = attempts
                requests.append({"path": self.path, "body": body})
            status, payload = handler_fn(current, body)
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
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}", requests
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def test_worker_with_real_bot_client_retries_429_logs_403_once_and_hides_token(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    bot_sleeps: list[float] = []

    def respond(attempt: int, _body: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        if attempt == 1:
            return (
                429,
                {
                    "ok": False,
                    "error_code": 429,
                    "description": f"Too Many Requests {TEST_TOKEN}",
                    "parameters": {"retry_after": 3},
                },
            )
        if attempt == 2:
            return (200, {"ok": True, "result": {"message_id": 1}})
        return (
            403,
            {
                "ok": False,
                "error_code": 403,
                "description": f"Forbidden {TEST_TOKEN}",
            },
        )

    daemon = FakeDaemonClient(
        details={
            "j-1": _job_detail("j-1"),
            "j-2": _job_detail("j-2"),
            "j-3": _job_detail("j-3"),
        },
        streams=[
            [
                {"job_id": "j-1", "kind": "terminal"},
                {"job_id": "j-2", "kind": "terminal"},
                {"job_id": "j-3", "kind": "terminal"},
            ]
        ],
    )

    with _fake_bot_api_server(respond, monkeypatch) as (base_url, requests):
        bot = TelegramBotClient(TEST_TOKEN, base_url=base_url, sleep=bot_sleeps.append)
        worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=lambda _s: None)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            _run_until_drained(worker, daemon)

    assert bot_sleeps == [3.0]
    assert len(requests) == 4
    assert requests[1]["body"]["chat_id"] == ALLOWED_USER_ID
    all_403_warnings = [
        r
        for r in caplog.records
        if r.levelno >= logging.WARNING
        and (
            "403" in r.getMessage()
            or "forbidden" in r.getMessage().lower()
            or getattr(r, "status_code", None) == 403
            or "forbidden" in str(getattr(r, "event", "")).lower()
        )
    ]
    assert len(all_403_warnings) == 1
    assert getattr(all_403_warnings[0], "event", None) == "telegram.alerts.forbidden"
    log_dump = caplog.text + " ".join(
        f"{r.getMessage()} {r.__dict__}" for r in caplog.records
    )
    assert TEST_TOKEN not in log_dump
    assert f"/bot{TEST_TOKEN}" not in log_dump
    assert base_url not in log_dump


def test_daemon_unavailable_at_start_seeds_without_catchup_alerts() -> None:
    sleeps: list[float] = []
    old_fail = _job_detail("historical-fail", finished_at=OLD_TS, updated_at=OLD_TS)
    old_q = _job_detail(
        "historical-q",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-hist", "text": "OLD-SECRET"},
    )

    class FlakySeedDaemon(FakeDaemonClient):
        def __init__(self) -> None:
            super().__init__(
                failed_jobs=[_job_summary(old_fail)],
                live_rows=[{"id": "historical-q", "pending_question": True}],
                details={"historical-fail": old_fail, "historical-q": old_q},
                streams=[[{"job_id": "", "kind": "resync"}]],
            )
            self._fail_seed = True

        def live(self) -> dict[str, Any]:
            if self._fail_seed:
                self._fail_seed = False
                raise DaemonUnavailable("daemon starting up")
            return super().live()

    daemon = FlakySeedDaemon()
    bot = FakeBotClient()
    worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon, sleep=sleeps.append)

    _run_until_drained(worker, daemon)

    assert sleeps == [1.0]
    assert bot.messages == []
    assert worker.seen_count == 0


def test_start_and_stop_manage_background_thread_cleanly() -> None:
    started = threading.Event()
    stopped = threading.Event()

    def blocking_stream(stop: threading.Event) -> Iterator[dict[str, Any]]:
        started.set()
        stop.wait(timeout=2.0)
        stopped.set()
        return
        yield  # pragma: no cover

    daemon = FakeDaemonClient(streams=[blocking_stream])
    worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient(), daemon=daemon)

    worker.start()
    try:
        assert started.wait(timeout=2.0), "AlertWorker background thread did not start"
    finally:
        worker.stop(timeout_s=2.0)

    assert stopped.is_set()
    assert not worker.is_alive


@contextmanager
def _fake_daemon_http_server(
    handler_cls: type[BaseHTTPRequestHandler],
    monkeypatch: pytest.MonkeyPatch,
) -> Iterator[int]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_cls)
    server.daemon_threads = True
    thread = threading.Thread(
        target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
    )
    thread.start()
    monkeypatch.setattr(
        daemon_control,
        "read_daemon_endpoint",
        lambda: ("127.0.0.1", server.server_port),
    )
    try:
        yield server.server_port
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2.0)


def _write_sse_chunk(handler: BaseHTTPRequestHandler, data: bytes) -> None:
    handler.wfile.write(f"{len(data):x}\r\n".encode("ascii") + data + b"\r\n")
    handler.wfile.flush()


def test_worker_subscribes_before_scan_on_startup_and_reconnect_and_dedupes_queued_frames(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    lock = threading.Lock()
    request_order: list[str] = []
    release_stream_2 = threading.Event()
    sse_count = 0
    jobs_count = 0
    live_count = 0

    seeded_only_fail = _job_detail("seeded-only-fail", finished_at=OLD_TS, updated_at=OLD_TS)
    raced_startup_fail = _job_detail("raced-startup-fail")
    post_seed_fail = _job_detail("post-seed-fail")
    between_fail = _job_detail("between-sub-and-scan")
    after_reconnect_fail = _job_detail("after-reconnect-scan")
    details = {
        "seeded-only-fail": seeded_only_fail,
        "raced-startup-fail": raced_startup_fail,
        "post-seed-fail": post_seed_fail,
        "between-sub-and-scan": between_fail,
        "after-reconnect-scan": after_reconnect_fail,
    }
    failed_snapshot = [_job_summary(seeded_only_fail), _job_summary(raced_startup_fail)]
    startup_scan_done = threading.Event()
    reconnect_scan_done = threading.Event()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            nonlocal sse_count, jobs_count, live_count
            path = urlsplit(self.path).path
            if path == "/dashboard/api/events":
                with lock:
                    sse_count += 1
                    conn_no = sse_count
                    request_order.append(f"events-{conn_no}")
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                _write_sse_chunk(self, b": connected\n\n")
                if conn_no == 1:
                    # Failed after subscribing and before startup scan finishes: must alert once.
                    _write_sse_chunk(
                        self, b'data: {"job_id":"raced-startup-fail","kind":"terminal"}\n\n'
                    )
                    assert startup_scan_done.wait(timeout=2.0)
                    # Fails right after startup scan while stream 1 is already subscribed.
                    _write_sse_chunk(
                        self, b'data: {"job_id":"post-seed-fail","kind":"terminal"}\n\n'
                    )
                    self.wfile.write(b"0\r\n\r\n")
                    self.wfile.flush()
                    return
                # Connection 2 (reconnect): between_fail lands between subscribe and rescan.
                with lock:
                    failed_snapshot.append(_job_summary(post_seed_fail))
                    failed_snapshot.append(_job_summary(between_fail))
                _write_sse_chunk(
                    self, b'data: {"job_id":"between-sub-and-scan","kind":"terminal"}\n\n'
                )
                assert reconnect_scan_done.wait(timeout=2.0)
                _write_sse_chunk(
                    self, b'data: {"job_id":"after-reconnect-scan","kind":"terminal"}\n\n'
                )
                release_stream_2.wait(timeout=5.0)
                return

            if path == "/dashboard/api/jobs":
                with lock:
                    jobs_count += 1
                    scan_no = jobs_count
                    request_order.append(f"jobs-{scan_no}")
                    payload = {"jobs": list(failed_snapshot), "next_cursor": None}
                self._send_json(payload)
                if scan_no == 2:
                    reconnect_scan_done.set()
                return

            if path == "/dashboard/api/live":
                with lock:
                    live_count += 1
                    live_no = live_count
                    request_order.append(f"live-{live_no}")
                self._send_json({"jobs": []})
                if live_no == 1:
                    startup_scan_done.set()
                return

            if path.startswith("/dashboard/api/jobs/"):
                job_id = path.rsplit("/", 1)[-1]
                self._send_json(details[job_id])
                return

            self.send_error(404)

        def _send_json(self, payload: dict[str, Any]) -> None:
            encoded = json.dumps(payload).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)

        def log_message(self, format: str, *args: Any) -> None:
            return

    got_four = threading.Event()

    def on_send(_msg: SentMessage) -> None:
        if len(bot.messages) + 1 >= 4:
            got_four.set()

    bot = FakeBotClient(on_send=on_send)
    with _fake_daemon_http_server(Handler, monkeypatch):
        worker = AlertWorker(
            DEFAULT_CONFIG,
            bot,
            sleep=lambda _s: None,
            initial_reconnect_delay_s=0.01,
            max_reconnect_delay_s=0.05,
        )
        worker.start()
        try:
            assert got_four.wait(timeout=3.0), (
                f"Expected 4 alerts, got {[m.button_url for m in bot.messages]}; "
                f"order={request_order}"
            )
            # Let any duplicate queued frame process if dedupe were broken.
            time.sleep(0.1)
        finally:
            release_stream_2.set()
            worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert request_order[:6] == ["events-1", "jobs-1", "live-1", "events-2", "jobs-2", "live-2"]
    assert [m.button_url.rsplit("/", 1)[-1] for m in bot.messages] == [
        "raced-startup-fail",
        "post-seed-fail",
        "between-sub-and-scan",
        "after-reconnect-scan",
    ]


def test_repeated_resyncs_at_capacity_never_realert_unchanged_failures_or_questions() -> None:
    initial_failed = [
        _job_detail(f"f-{i}", finished_at=OLD_TS, updated_at=OLD_TS) for i in range(4)
    ]
    initial_questions = [
        _job_detail(
            f"jq-{i}",
            state="running",
            failure_kind=None,
            pending_question={"question_id": f"q-{i}", "text": f"SECRET-Q-{i}"},
        )
        for i in range(3)
    ]
    new_fail = _job_detail("f-new")
    new_question = _job_detail(
        "jq-new",
        state="running",
        failure_kind=None,
        pending_question={"question_id": "q-new", "text": "SECRET-Q-NEW"},
    )

    details: dict[str, dict[str, Any] | list[dict[str, Any]]] = {
        **{d["id"]: d for d in initial_failed},
        **{d["id"]: d for d in initial_questions},
        "f-new": new_fail,
        "jq-new": new_question,
    }

    daemon = FakeDaemonClient(
        failed_jobs=[_job_summary(d) for d in initial_failed],
        live_rows=[{"id": d["id"], "pending_question": True} for d in initial_questions],
        details=details,
    )

    def stream_1(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        yield {"job_id": "", "kind": "resync"}
        yield {"job_id": "", "kind": "resync"}
        yield {"job_id": "", "kind": "resync"}
        raise DaemonUnavailable("reconnect with unchanged snapshot")

    def stream_2(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        yield {"job_id": "", "kind": "resync"}
        daemon.failed_jobs.append(_job_summary(new_fail))
        daemon.live_rows.append({"id": "jq-new", "pending_question": True})
        yield {"job_id": "", "kind": "resync"}
        yield {"job_id": "", "kind": "resync"}

    daemon._streams.append(stream_1)
    daemon._streams.append(stream_2)
    bot = FakeBotClient()
    worker = AlertWorker(
        DEFAULT_CONFIG,
        bot,
        daemon=daemon,
        sleep=lambda _s: None,
        max_seen_keys=3,
    )

    _run_until_drained(worker, daemon)

    assert worker.seen_count == 2
    assert [m.button_url.rsplit("/", 1)[-1] for m in bot.messages] == ["f-new", "jq-new"]


def test_watermark_exceeding_cap_old_failures_never_alert_across_changing_snapshots() -> None:
    watermark = datetime(2026, 12, 9, 7, 0, 0, tzinfo=UTC)
    before_ts = "2026-12-09T06:59:59+00:00"
    at_ts = "2026-12-09T07:00:00+00:00"
    after_ts = "2026-12-09T07:00:05+00:00"

    old_failures = [
        _job_detail(f"old-{i}", finished_at=before_ts, updated_at=before_ts) for i in range(5)
    ]
    old_finished_updated_later = _job_detail(
        "old-finished-at",
        finished_at=before_ts,
        updated_at=after_ts,
    )
    old_extra = _job_detail("old-extra", finished_at=before_ts, updated_at=before_ts)
    new_fail = _job_detail("new-at-watermark", finished_at=None, updated_at=at_ts)

    details: dict[str, dict[str, Any] | list[dict[str, Any]]] = {
        **{d["id"]: d for d in old_failures},
        "old-finished-at": old_finished_updated_later,
        "old-extra": old_extra,
        "new-at-watermark": new_fail,
    }
    daemon = FakeDaemonClient(
        failed_jobs=[
            *[_job_summary(d) for d in old_failures],
            _job_summary(old_finished_updated_later, include_finished_at=True),
            _job_summary(new_fail),
        ],
        details=details,
    )

    def stream(_stop: threading.Event) -> Iterator[dict[str, Any]]:
        # Live terminal frame for an old failure must not alert.
        yield {"job_id": "old-0", "kind": "terminal"}
        yield {"job_id": "old-finished-at", "kind": "terminal"}
        # Rescan finds new_fail among >cap old failures -> alerts once.
        yield {"job_id": "", "kind": "resync"}
        # Live terminal frame for the same new_fail -> deduplicated.
        yield {"job_id": "new-at-watermark", "kind": "terminal"}
        # Snapshot changes while history exceeds cap (3): old failures must still never alert.
        daemon.failed_jobs.append(_job_summary(old_extra))
        yield {"job_id": "", "kind": "resync"}
        daemon.failed_jobs.pop(0)
        yield {"job_id": "", "kind": "resync"}

    daemon._streams.append(stream)
    bot = FakeBotClient()
    worker = AlertWorker(
        DEFAULT_CONFIG,
        bot,
        daemon=daemon,
        sleep=lambda _s: None,
        max_seen_keys=3,
        now=lambda: watermark,
    )

    _run_until_drained(worker, daemon)

    assert [m.button_url.rsplit("/", 1)[-1] for m in bot.messages] == ["new-at-watermark"]
    assert worker.seen_count == 1
    assert _total_retained_keys(worker) <= 3


def test_partial_scans_bound_total_retained_dedupe_keys_to_cap() -> None:
    class PartialScanDaemon(FakeDaemonClient):
        def __init__(self) -> None:
            super().__init__(
                failed_jobs=[_job_summary(_job_detail(f"seed-{i}")) for i in range(4)],
                streams=[
                    [{"job_id": "", "kind": "resync"}],
                    [{"job_id": "", "kind": "resync"}],
                    [{"job_id": "", "kind": "resync"}],
                    [],
                ],
            )
            self._batch = 0

        def jobs(self, **filters: str | int | None) -> dict[str, Any]:
            cursor = filters.get("cursor")
            if self._batch == 0:
                self._batch = 1
                return super().jobs(**filters)
            if cursor is None:
                batch = self._batch
                self._batch += 1
                items = [_job_summary(_job_detail(f"partial-{batch}-{i}")) for i in range(4)]
                if batch <= 3:
                    return {"jobs": items, "next_cursor": f"c-{batch}"}
                return {"jobs": items, "next_cursor": None}
            raise DaemonUnavailable("page 2 failed mid-scan")

    daemon = PartialScanDaemon()
    bot = FakeBotClient()
    worker = AlertWorker(
        DEFAULT_CONFIG,
        bot,
        daemon=daemon,
        sleep=lambda _s: None,
        max_seen_keys=3,
    )

    _run_until_drained(worker, daemon)

    assert worker.seen_count <= 3
    assert _total_retained_keys(worker) <= 3


def test_stop_returns_promptly_when_sse_stream_is_idle_with_no_lines(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    sse_opened = threading.Event()
    seed_done = threading.Event()
    release_server = threading.Event()

    class IdleHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            path = urlsplit(self.path).path
            if path == "/dashboard/api/events":
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                sse_opened.set()
                release_server.wait(timeout=5.0)
                return
            payload = {"jobs": [], "next_cursor": None} if path == "/dashboard/api/jobs" else {"jobs": []}
            encoded = json.dumps(payload).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)
            if path == "/dashboard/api/live":
                seed_done.set()

        def log_message(self, format: str, *args: Any) -> None:
            return

    with _fake_daemon_http_server(IdleHandler, monkeypatch):
        worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient())
        with caplog.at_level(logging.WARNING, logger="refract"):
            worker.start()
            try:
                assert sse_opened.wait(timeout=2.0)
                assert seed_done.wait(timeout=2.0)
                started = time.monotonic()
                worker.stop(timeout_s=1.0)
                elapsed = time.monotonic() - started
            finally:
                release_server.set()
                if worker.is_alive:
                    worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert elapsed < 0.8
    assert not any(
        getattr(r, "event", None) in {"telegram.alerts.stream_error", "telegram.alerts.crashed"}
        for r in caplog.records
    )


def test_stop_interrupts_bot_429_retry_after_sleep_promptly(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    got_429_attempt = threading.Event()

    def respond(_attempt: int, _body: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        got_429_attempt.set()
        return (
            429,
            {
                "ok": False,
                "error_code": 429,
                "description": "Too Many Requests",
                "parameters": {"retry_after": 30},
            },
        )

    daemon = FakeDaemonClient(
        details={"j-429": _job_detail("j-429")},
        streams=[[{"job_id": "j-429", "kind": "terminal"}]],
    )

    with _fake_bot_api_server(respond, monkeypatch) as (base_url, requests):
        bot = TelegramBotClient(TEST_TOKEN, base_url=base_url)
        worker = AlertWorker(DEFAULT_CONFIG, bot, daemon=daemon)
        with caplog.at_level(logging.ERROR, logger="refract"):
            worker.start()
            try:
                assert got_429_attempt.wait(timeout=2.0)
                started = time.monotonic()
                worker.stop(timeout_s=1.0)
                elapsed = time.monotonic() - started
            finally:
                if worker.is_alive:
                    worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert elapsed < 0.8
    assert len(requests) == 1
    assert not any(
        getattr(r, "event", None) == "telegram.alerts.send_failed" for r in caplog.records
    )


def test_truncated_sse_stream_reconnects_and_resumes_alert_delivery(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    lock = threading.Lock()
    sse_attempts = 0
    release_second = threading.Event()
    after_detail = _job_detail("after-truncate")

    class TruncatingHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            nonlocal sse_attempts
            path = urlsplit(self.path).path
            if path == "/dashboard/api/events":
                with lock:
                    sse_attempts += 1
                    attempt = sse_attempts
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                _write_sse_chunk(self, b": connected\n\n")
                if attempt == 1:
                    self.wfile.write(b'40\r\ndata: {"job_id":"cut"')
                    self.wfile.flush()
                    self.close_connection = True
                    return
                _write_sse_chunk(
                    self, b'data: {"job_id":"after-truncate","kind":"terminal"}\n\n'
                )
                release_second.wait(timeout=5.0)
                return

            if path == "/dashboard/api/jobs/after-truncate":
                payload = after_detail
            elif path == "/dashboard/api/jobs":
                payload = {"jobs": [], "next_cursor": None}
            else:
                payload = {"jobs": []}
            encoded = json.dumps(payload).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)

        def log_message(self, format: str, *args: Any) -> None:
            return

    delivered = threading.Event()
    bot = FakeBotClient(on_send=lambda _msg: delivered.set())

    with _fake_daemon_http_server(TruncatingHandler, monkeypatch):
        worker = AlertWorker(
            DEFAULT_CONFIG,
            bot,
            sleep=lambda _s: None,
            initial_reconnect_delay_s=0.01,
            max_reconnect_delay_s=0.05,
        )
        with caplog.at_level(logging.WARNING, logger="refract"):
            worker.start()
            try:
                assert delivered.wait(timeout=3.0), "AlertWorker did not recover from truncated SSE"
            finally:
                release_second.set()
                worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert [m.button_url.rsplit("/", 1)[-1] for m in bot.messages] == ["after-truncate"]
    assert not any(
        getattr(r, "event", None) == "telegram.alerts.crashed" for r in caplog.records
    )

    # Also verify direct http.client.IncompleteRead from a custom AlertDaemonClient reconnects.
    direct_daemon = FakeDaemonClient(
        details={"direct-after": _job_detail("direct-after")},
        streams=[
            http.client.IncompleteRead(b"partial"),
            [{"job_id": "direct-after", "kind": "terminal"}],
        ],
    )
    direct_bot = FakeBotClient()
    direct_worker = AlertWorker(
        DEFAULT_CONFIG,
        direct_bot,
        daemon=direct_daemon,
        sleep=lambda _s: None,
    )
    _run_until_drained(direct_worker, direct_daemon)
    assert [m.button_url.rsplit("/", 1)[-1] for m in direct_bot.messages] == ["direct-after"]


def test_stop_returns_promptly_when_sse_server_withholds_headers(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    request_accepted = threading.Event()
    release_server = threading.Event()

    class SilentHeaderHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            request_accepted.set()
            release_server.wait(timeout=5.0)

        def log_message(self, format: str, *args: Any) -> None:
            return

    with _fake_daemon_http_server(SilentHeaderHandler, monkeypatch):
        worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient())
        with caplog.at_level(logging.WARNING, logger="refract"):
            worker.start()
            try:
                assert request_accepted.wait(timeout=2.0)
                started = time.monotonic()
                worker.stop(timeout_s=1.0)
                elapsed = time.monotonic() - started
            finally:
                release_server.set()
                if worker.is_alive:
                    worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert elapsed < 0.8
    assert not any(
        getattr(r, "event", None) in {"telegram.alerts.stream_error", "telegram.alerts.crashed"}
        for r in caplog.records
    )


def test_stop_returns_promptly_for_localhost_without_calling_getaddrinfo(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    request_accepted = threading.Event()
    release_server = threading.Event()

    class SilentHeaderHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:
            request_accepted.set()
            release_server.wait(timeout=5.0)

        def log_message(self, format: str, *args: Any) -> None:
            return

    def forbid_getaddrinfo(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("SSE setup must not call socket.getaddrinfo for localhost")

    with _fake_daemon_http_server(SilentHeaderHandler, monkeypatch) as port:
        monkeypatch.setattr(daemon_control, "read_daemon_endpoint", lambda: ("localhost", port))
        monkeypatch.setattr(socket, "getaddrinfo", forbid_getaddrinfo)
        worker = AlertWorker(DEFAULT_CONFIG, FakeBotClient())
        worker.start()
        try:
            assert request_accepted.wait(timeout=2.0)
            started = time.monotonic()
            worker.stop(timeout_s=1.0)
            elapsed = time.monotonic() - started
        finally:
            release_server.set()
            if worker.is_alive:
                worker.stop(timeout_s=2.0)

    assert not worker.is_alive
    assert elapsed < 0.8
