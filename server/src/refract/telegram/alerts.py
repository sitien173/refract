"""Background alert worker for Telegram job failure and worker question notifications."""

from __future__ import annotations

import http.client
import threading
from collections import OrderedDict
from collections.abc import Callable, Iterator
from datetime import UTC, datetime
from typing import Any, Protocol, Self
from urllib.parse import quote

from refract.config.models import TelegramConfig
from refract.daemon_client import ApiError, DaemonUnavailable
from refract.logging_setup import get_logger
from refract.models import TERMINAL_STATES
from refract.telegram.bot import TelegramBotClient, TelegramBotError, TelegramForbiddenError
from refract.telegram.gateway import _GatewayDaemonClient

log = get_logger("telegram.alerts")

MAX_SEEN_KEYS = 10_000
INITIAL_RECONNECT_DELAY_S = 1.0
MAX_RECONNECT_DELAY_S = 30.0
TERMINAL_RECHECK_DELAY_S = 1.0
DEFAULT_STOP_TIMEOUT_S = 5.0

_FAILED_ALERT_TITLE = "Refract job failed"
_QUESTION_ALERT_TITLE = "Refract worker asked a question"
_OPEN_JOB_BUTTON = "Open job"
_METADATA_FIELDS = ("agent", "target", "failure_kind", "project_root")

type AlertKey = tuple[str, str] | tuple[str, str, str]


class AlertDaemonClient(Protocol):
    """Read-only daemon client surface used by the Telegram alert worker."""

    def events(self, stop: threading.Event) -> Iterator[dict[str, Any]]: ...

    def jobs(self, **filters: str | int | None) -> dict[str, Any]: ...

    def job(self, job_id: str) -> dict[str, Any]: ...

    def live(self) -> dict[str, Any]: ...


class AlertBotClient(Protocol):
    """Send-only Telegram Bot API surface used by the alert worker."""

    def send_message(
        self,
        chat_id: int,
        text: str,
        button_text: str,
        button_url: str,
    ) -> dict[str, Any]: ...


def _clean_text(value: Any) -> str:
    if not isinstance(value, str):
        return ""
    return " ".join(value.split())


def _repo_name(project_root: Any) -> str:
    if not isinstance(project_root, str):
        return ""
    normalized = project_root.strip().replace("\\", "/").rstrip("/")
    if not normalized:
        return ""
    leaf = normalized.rsplit("/", 1)[-1]
    if not leaf or leaf.endswith(":"):
        return ""
    return " ".join(leaf.split())


def _failure_kind(payload: dict[str, Any]) -> str:
    direct = _clean_text(payload.get("failure_kind"))
    if direct:
        return direct
    result = payload.get("result")
    if isinstance(result, dict):
        return _clean_text(result.get("failure_kind"))
    return ""


def _format_alert(
    title: str,
    job_id: str,
    payload: dict[str, Any],
    *,
    include_failure: bool,
) -> str:
    lines = [title, f"Job: {_clean_text(job_id) or job_id}"]
    state = _clean_text(payload.get("state"))
    if state:
        lines.append(f"State: {state}")
    agent = _clean_text(payload.get("agent"))
    if agent:
        lines.append(f"Agent: {agent}")
    target = _clean_text(payload.get("target"))
    if target:
        lines.append(f"Target: {target}")
    if include_failure:
        kind = _failure_kind(payload)
        if kind:
            lines.append(f"Failure: {kind}")
    repo = _repo_name(payload.get("project_root"))
    if repo:
        lines.append(f"Repo: {repo}")
    return "\n".join(lines)


def _button_url(public_url: str, job_id: str) -> str:
    return f"{public_url}/miniapp/jobs/{quote(job_id, safe='')}"


def _as_utc(value: datetime) -> datetime:
    if value.tzinfo is None:
        return value.replace(tzinfo=UTC)
    return value.astimezone(UTC)


def _parse_utc_timestamp(value: Any) -> datetime | None:
    if not isinstance(value, str):
        return None
    cleaned = value.strip()
    if not cleaned:
        return None
    try:
        parsed = datetime.fromisoformat(cleaned)
    except ValueError:
        return None
    return _as_utc(parsed)


def _finish_time(payload: dict[str, Any]) -> datetime | None:
    finished = _parse_utc_timestamp(payload.get("finished_at"))
    if finished is not None:
        return finished
    return _parse_utc_timestamp(payload.get("updated_at"))


class AlertWorker:
    """Watches daemon SSE events and sends deduplicated Telegram alerts."""

    def __init__(
        self,
        config: TelegramConfig,
        bot: AlertBotClient,
        *,
        daemon: AlertDaemonClient | None = None,
        sleep: Callable[[float], None] | None = None,
        now: Callable[[], datetime] | None = None,
        max_seen_keys: int = MAX_SEEN_KEYS,
        initial_reconnect_delay_s: float = INITIAL_RECONNECT_DELAY_S,
        max_reconnect_delay_s: float = MAX_RECONNECT_DELAY_S,
        terminal_recheck_delay_s: float = TERMINAL_RECHECK_DELAY_S,
    ) -> None:
        if isinstance(max_seen_keys, bool) or max_seen_keys < 1:
            raise ValueError("max_seen_keys must be at least 1")
        if isinstance(initial_reconnect_delay_s, bool) or initial_reconnect_delay_s <= 0:
            raise ValueError("initial_reconnect_delay_s must be positive")
        if (
            isinstance(max_reconnect_delay_s, bool)
            or max_reconnect_delay_s < initial_reconnect_delay_s
        ):
            raise ValueError("max_reconnect_delay_s must be >= initial_reconnect_delay_s")
        if isinstance(terminal_recheck_delay_s, bool) or terminal_recheck_delay_s < 0:
            raise ValueError("terminal_recheck_delay_s must be non-negative")

        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self._seen: OrderedDict[AlertKey, None] = OrderedDict()
        self._initial_questions: set[AlertKey] = set()
        self._questions_seeded = False
        self._started_at: datetime | None = None
        self._forbidden_logged = False

        self._config = config
        self._public_url = config.public_url.strip().rstrip("/")
        self._bot: AlertBotClient = (
            bot.with_stop(self._stop) if isinstance(bot, TelegramBotClient) else bot
        )
        self._daemon: AlertDaemonClient = daemon if daemon is not None else _GatewayDaemonClient()
        self._sleep = sleep
        self._now = now
        self._max_seen_keys = max_seen_keys
        self._initial_reconnect_delay_s = float(initial_reconnect_delay_s)
        self._max_reconnect_delay_s = float(max_reconnect_delay_s)
        self._terminal_recheck_delay_s = float(terminal_recheck_delay_s)

    @property
    def seen_count(self) -> int:
        with self._lock:
            return len(self._seen)

    @property
    def is_alive(self) -> bool:
        with self._lock:
            return self._thread is not None and self._thread.is_alive()

    def _now_utc(self) -> datetime:
        if self._now is not None:
            return _as_utc(self._now())
        return datetime.now(UTC)

    def _watermark(self) -> datetime:
        with self._lock:
            if self._started_at is None:
                self._started_at = self._now_utc()
            return self._started_at

    def _finished_at_or_after_start(self, payload: dict[str, Any]) -> bool:
        finish_time = _finish_time(payload)
        return finish_time is not None and finish_time >= self._watermark()

    def start(self) -> None:
        """Start the background alert worker thread."""
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                return
            self._stop.clear()
            self._started_at = self._now_utc()
            thread = threading.Thread(
                target=self._run,
                name="refract-telegram-alerts",
                daemon=True,
            )
            self._thread = thread
            thread.start()

    def stop(self, timeout_s: float = DEFAULT_STOP_TIMEOUT_S) -> None:
        """Signal the worker thread to stop and wait for it to finish."""
        self._stop.set()
        with self._lock:
            thread = self._thread
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=timeout_s)
        with self._lock:
            if self._thread is thread and thread is not None and not thread.is_alive():
                self._thread = None

    def __enter__(self) -> Self:
        self.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.stop()

    def _wait(self, seconds: float) -> bool:
        if self._sleep is not None:
            self._sleep(seconds)
            return self._stop.is_set()
        return self._stop.wait(seconds)

    def _is_seen(self, key: AlertKey) -> bool:
        with self._lock:
            return key in self._seen

    def _is_question_suppressed(self, key: AlertKey) -> bool:
        with self._lock:
            return key in self._seen or key in self._initial_questions

    def _remember(self, key: AlertKey) -> None:
        with self._lock:
            self._initial_questions.discard(key)
            if key in self._seen:
                return
            self._seen[key] = None
            while len(self._seen) > self._max_seen_keys:
                self._seen.popitem(last=False)

    def _run(self) -> None:
        self._watermark()
        delay = self._initial_reconnect_delay_s
        needs_rescan = False
        try:
            while not self._stop.is_set():
                received_frame = False
                stream: Iterator[dict[str, Any]] | None = None
                try:
                    stream = self._daemon.events(self._stop)
                    if self._stop.is_set():
                        return
                    if not self._questions_seeded:
                        self._scan_failed_jobs()
                        if self._stop.is_set():
                            return
                        self._scan_live_questions(send_alerts=False)
                        if self._stop.is_set():
                            return
                        self._questions_seeded = True
                        delay = self._initial_reconnect_delay_s
                    elif needs_rescan:
                        self._rescan()
                        if self._stop.is_set():
                            return
                        needs_rescan = False
                    for frame in stream:
                        if self._stop.is_set():
                            return
                        received_frame = True
                        delay = self._initial_reconnect_delay_s
                        self._handle_frame(frame)
                except (
                    DaemonUnavailable,
                    ApiError,
                    http.client.HTTPException,
                    OSError,
                    ValueError,
                ) as exc:
                    if self._stop.is_set():
                        return
                    log.warning(
                        "Alert worker daemon stream error (%s); reconnecting",
                        type(exc).__name__,
                        extra={
                            "event": "telegram.alerts.stream_error",
                            "error_kind": type(exc).__name__,
                        },
                    )
                finally:
                    if stream is not None:
                        close_fn = getattr(stream, "close", None)
                        if callable(close_fn):
                            try:
                                close_fn()
                            except (OSError, http.client.HTTPException):
                                pass
                if self._stop.is_set():
                    return
                needs_rescan = self._questions_seeded
                if received_frame:
                    delay = self._initial_reconnect_delay_s
                if self._wait(delay):
                    return
                delay = min(delay * 2.0, self._max_reconnect_delay_s)
        except Exception:
            log.exception(
                "Telegram alert worker stopped unexpectedly",
                extra={"event": "telegram.alerts.crashed"},
            )

    def _handle_frame(self, frame: dict[str, Any]) -> None:
        kind = frame.get("kind")
        if kind == "resync":
            self._rescan()
            return
        job_id = frame.get("job_id")
        if not isinstance(job_id, str) or not job_id:
            return
        if kind == "terminal":
            self._handle_terminal(job_id)
        elif kind == "question":
            self._handle_question(job_id)

    def _handle_terminal(self, job_id: str) -> None:
        key: AlertKey = ("failed", job_id)
        if self._is_seen(key):
            return
        detail = self._read_job_detail(job_id)
        if detail is None:
            return
        if detail.get("state") not in TERMINAL_STATES:
            if self._wait(self._terminal_recheck_delay_s):
                return
            detail = self._read_job_detail(job_id)
            if detail is None:
                return
        if detail.get("state") != "failed":
            return
        if not self._finished_at_or_after_start(detail):
            return
        if self._is_seen(key):
            return
        self._deliver_failed_alert(job_id, detail, key)

    def _handle_question(self, job_id: str) -> None:
        detail = self._read_job_detail(job_id)
        if detail is None:
            return
        question_id = self._pending_question_id(detail)
        if question_id is None:
            return
        key: AlertKey = ("question", job_id, question_id)
        if self._is_question_suppressed(key):
            return
        self._deliver_question_alert(job_id, detail, key)

    def _rescan(self) -> None:
        self._scan_failed_jobs()
        if self._stop.is_set():
            return
        self._scan_live_questions(send_alerts=True)

    def _scan_failed_jobs(self) -> None:
        watermark = self._watermark()
        cursor: str | None = None
        seen_cursors: set[str] = set()
        while not self._stop.is_set():
            page = (
                self._daemon.jobs(state="failed", cursor=cursor)
                if cursor
                else self._daemon.jobs(state="failed")
            )
            raw_jobs = page.get("jobs")
            if isinstance(raw_jobs, list):
                for item in raw_jobs:
                    if self._stop.is_set():
                        return
                    if not isinstance(item, dict):
                        continue
                    job_id = item.get("id")
                    if not isinstance(job_id, str) or not job_id:
                        continue
                    state = item.get("state")
                    if isinstance(state, str) and state != "failed":
                        continue
                    key: AlertKey = ("failed", job_id)
                    if self._is_seen(key):
                        continue
                    summary_finish = _finish_time(item)
                    if summary_finish is not None and summary_finish < watermark:
                        continue
                    payload = (
                        self._resolve_failed_payload(job_id, item)
                        if summary_finish is not None
                        else self._read_failed_detail(job_id)
                    )
                    if payload is None:
                        continue
                    if not self._finished_at_or_after_start(payload):
                        continue
                    self._deliver_failed_alert(job_id, payload, key)
            next_cursor = page.get("next_cursor")
            if (
                not isinstance(next_cursor, str)
                or not next_cursor
                or next_cursor in seen_cursors
            ):
                break
            seen_cursors.add(next_cursor)
            cursor = next_cursor

    def _scan_live_questions(self, *, send_alerts: bool) -> None:
        live_payload = self._daemon.live()
        raw_jobs = live_payload.get("jobs")
        entries: list[tuple[AlertKey, str, dict[str, Any]]] = []
        had_read_error = False
        if isinstance(raw_jobs, list):
            for row in raw_jobs:
                if self._stop.is_set():
                    return
                if not isinstance(row, dict) or not row.get("pending_question"):
                    continue
                job_id = row.get("id")
                if not isinstance(job_id, str) or not job_id:
                    continue
                detail = self._read_job_detail(job_id)
                if detail is None:
                    had_read_error = True
                    continue
                question_id = self._pending_question_id(detail)
                if question_id is None:
                    continue
                entries.append((("question", job_id, question_id), job_id, detail))
        if self._stop.is_set():
            return
        live_keys = {key for key, _, _ in entries}
        if not send_alerts:
            with self._lock:
                self._initial_questions = live_keys
            return
        for key, job_id, detail in entries:
            if self._stop.is_set():
                return
            if self._is_question_suppressed(key):
                continue
            self._deliver_question_alert(job_id, detail, key)
        if not self._stop.is_set() and not had_read_error:
            with self._lock:
                self._initial_questions.intersection_update(live_keys)

    def _read_failed_detail(self, job_id: str) -> dict[str, Any] | None:
        detail = self._read_job_detail(job_id)
        if detail is None or detail.get("state") != "failed":
            return None
        return detail

    def _resolve_failed_payload(
        self,
        job_id: str,
        summary: dict[str, Any],
    ) -> dict[str, Any] | None:
        if any(field in summary for field in _METADATA_FIELDS):
            if "state" not in summary:
                return {**summary, "state": "failed"}
            return summary
        detail = self._read_job_detail(job_id)
        if detail is None:
            return None
        if detail.get("state") != "failed":
            return None
        return detail

    def _read_job_detail(self, job_id: str) -> dict[str, Any] | None:
        try:
            detail = self._daemon.job(job_id)
        except ApiError as exc:
            log.warning(
                "Alert worker failed to read job detail (status=%d, code=%s)",
                exc.status,
                exc.code,
                extra={
                    "event": "telegram.alerts.job_read_failed",
                    "job_id": job_id,
                    "status_code": exc.status,
                    "code": exc.code,
                },
            )
            return None
        return detail if isinstance(detail, dict) else None

    @staticmethod
    def _pending_question_id(detail: dict[str, Any]) -> str | None:
        pending = detail.get("pending_question")
        if not isinstance(pending, dict):
            return None
        question_id = pending.get("question_id")
        return question_id if isinstance(question_id, str) and question_id else None

    def _deliver_failed_alert(
        self,
        job_id: str,
        payload: dict[str, Any],
        key: AlertKey,
    ) -> None:
        text = _format_alert(_FAILED_ALERT_TITLE, job_id, payload, include_failure=True)
        self._send_and_mark(key, job_id, text, alert_kind="failed")

    def _deliver_question_alert(
        self,
        job_id: str,
        payload: dict[str, Any],
        key: AlertKey,
    ) -> None:
        text = _format_alert(_QUESTION_ALERT_TITLE, job_id, payload, include_failure=False)
        self._send_and_mark(key, job_id, text, alert_kind="question")

    def _send_and_mark(
        self,
        key: AlertKey,
        job_id: str,
        text: str,
        *,
        alert_kind: str,
    ) -> None:
        url = _button_url(self._public_url, job_id)
        try:
            self._bot.send_message(
                self._config.user_id,
                text,
                _OPEN_JOB_BUTTON,
                url,
            )
        except TelegramForbiddenError:
            if not self._forbidden_logged:
                self._forbidden_logged = True
                log.warning(
                    "Telegram bot cannot message the configured user (HTTP 403); "
                    "press Start in the bot chat to enable alerts",
                    extra={"event": "telegram.alerts.forbidden"},
                )
        except TelegramBotError as exc:
            if self._stop.is_set():
                return
            log.error(
                "Dropped Telegram %s alert after bot error (status=%s)",
                alert_kind,
                exc.status_code,
                extra={
                    "event": "telegram.alerts.send_failed",
                    "alert_kind": alert_kind,
                    "job_id": job_id,
                    "status_code": exc.status_code,
                },
            )
        self._remember(key)


__all__ = [
    "DEFAULT_STOP_TIMEOUT_S",
    "INITIAL_RECONNECT_DELAY_S",
    "MAX_RECONNECT_DELAY_S",
    "MAX_SEEN_KEYS",
    "TERMINAL_RECHECK_DELAY_S",
    "AlertBotClient",
    "AlertDaemonClient",
    "AlertWorker",
]
