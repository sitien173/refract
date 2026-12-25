from __future__ import annotations

import os
from unittest.mock import MagicMock
from urllib.request import Request

import pytest
from notifypy import Notify as RealNotify

from refract import notifications, updater
from refract.models import JobResult, JobView
from refract.notifications import send_job_notification, send_update_notification


def _make_job(
    *,
    state: str = "succeeded",
    session: str = "test-ctx",
    agent: str = "worker",
    target_id: str = "primary",
    result_text: str = "",
    result_error: str = "",
) -> JobView:
    return JobView(
        id="job-123",
        project_id="proj-456",
        agent=agent,
        profile="balanced",
        state=state,  # type: ignore[arg-type]
        session=session,
        target_id=target_id,
        attempts=1,
        created_at="2026-10-05T00:00:00Z",
        updated_at="2026-10-05T00:01:00Z",
        result=JobResult(text=result_text, error=result_error),
    )


def test_send_job_notification_success(monkeypatch: pytest.MonkeyPatch) -> None:
    mock_notify_instance = MagicMock()
    mock_notify_instance.send.return_value = True
    mock_notify_cls = MagicMock(return_value=mock_notify_instance)
    monkeypatch.setattr("refract.notifications.Notify", mock_notify_cls)

    job = _make_job(state="succeeded", session="auth", agent="worker", target_id="codex-1")
    result = send_job_notification(job, "web-app")

    assert result is True
    mock_notify_cls.assert_called_once_with()
    assert mock_notify_instance.application_name == "Refract"
    assert mock_notify_instance.title == "Refract job succeeded"
    assert mock_notify_instance.message == "web-app / auth / worker / codex-1"
    mock_notify_instance.send.assert_called_once_with(block=True)


def test_send_job_notification_empty_target_renders_dash(monkeypatch: pytest.MonkeyPatch) -> None:
    mock_notify_instance = MagicMock()
    mock_notify_instance.send.return_value = True
    monkeypatch.setattr("refract.notifications.Notify", MagicMock(return_value=mock_notify_instance))

    job = _make_job(state="cancelled", session="feature", agent="review", target_id="")
    result = send_job_notification(job, "cli-tool")

    assert result is True
    assert mock_notify_instance.title == "Refract job cancelled"
    assert mock_notify_instance.message == "cli-tool / feature / review / -"


def test_send_job_notification_omits_sensitive_content(monkeypatch: pytest.MonkeyPatch) -> None:
    mock_notify_instance = MagicMock()
    mock_notify_instance.send.return_value = True
    monkeypatch.setattr("refract.notifications.Notify", MagicMock(return_value=mock_notify_instance))

    secret_text = "SECRET_PASSWORD_12345"
    secret_error = "FAILED_AUTHENTICATION_TOKEN_XYZ"
    job = _make_job(result_text=secret_text, result_error=secret_error)

    send_job_notification(job, "infra")

    assert secret_text not in mock_notify_instance.message
    assert secret_error not in mock_notify_instance.message
    assert secret_text not in mock_notify_instance.title
    assert secret_error not in mock_notify_instance.title


@pytest.mark.parametrize(
    ("raw_return", "expected"),
    [
        (True, True),
        (False, False),
        (1, True),
        (0, False),
        (None, False),
        ("ok", True),
    ],
)
def test_send_job_notification_converts_result_to_bool(
    monkeypatch: pytest.MonkeyPatch, raw_return: object, expected: bool
) -> None:
    mock_notify_instance = MagicMock()
    mock_notify_instance.send.return_value = raw_return
    monkeypatch.setattr("refract.notifications.Notify", MagicMock(return_value=mock_notify_instance))

    job = _make_job()
    assert send_job_notification(job, "proj") is expected


def test_send_update_notification_sets_fields_and_constructs_fresh_notify(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    created: list[FakeNotify] = []

    class FakeNotify:
        def __init__(self) -> None:
            self.application_name = ""
            self.title = ""
            self.message = ""
            self.send_calls: list[bool] = []
            created.append(self)

        def send(self, *, block: bool = True) -> bool:
            self.send_calls.append(block)
            return True

    monkeypatch.setattr("refract.notifications.Notify", FakeNotify)

    assert send_update_notification("4.2.0") is True
    assert send_update_notification("4.3.0") is True
    assert len(created) == 2
    assert created[0].application_name == "Refract"
    assert created[0].title == "Refract update available"
    assert created[0].message == "Refract 4.2.0 is available. Run: refract update"
    assert created[0].send_calls == [True]
    assert created[1].message == "Refract 4.3.0 is available. Run: refract update"


@pytest.mark.parametrize(
    ("raw_return", "expected"),
    [
        (True, True),
        (False, False),
        (1, True),
        (0, False),
        (None, False),
        ("ok", True),
    ],
    ids=["true", "false", "one", "zero", "none", "str"],
)
def test_send_update_notification_converts_result_to_bool(
    monkeypatch: pytest.MonkeyPatch, raw_return: object, expected: bool
) -> None:
    class FakeNotify:
        def __init__(self) -> None:
            self.application_name = ""
            self.title = ""
            self.message = ""

        def send(self, *, block: bool = True) -> object:
            return raw_return

    monkeypatch.setattr("refract.notifications.Notify", FakeNotify)
    assert send_update_notification("4.2.0") is expected


def test_conftest_isolates_updater_notifications_and_opt_out_env() -> None:
    assert os.environ.get("REFRACT_NO_UPDATE_CHECK") is None
    assert notifications.Notify is not RealNotify
    assert send_update_notification("4.2.0") is True
    assert updater._open_release.__module__ != "refract.updater"
    with pytest.raises(AssertionError):
        updater._open_release(Request(updater.RELEASE_URL), 1.0)


@pytest.mark.parametrize(
    ("kind", "title"),
    [("question", "Refract question"), ("reply", "Refract session waiting")],
)
def test_send_session_ask_notification_sets_title_and_project_only(
    monkeypatch: pytest.MonkeyPatch, kind: str, title: str
) -> None:
    instance = MagicMock()
    instance.send.return_value = True
    cls = MagicMock(return_value=instance)
    monkeypatch.setattr("refract.notifications.Notify", cls)

    assert notifications.send_session_ask_notification(kind, "web-app") is True

    cls.assert_called_once_with()
    assert instance.application_name == "Refract"
    assert instance.title == title
    assert instance.message == "web-app"
    instance.send.assert_called_once_with(block=True)


@pytest.mark.parametrize(("raw", "expected"), [(True, True), (False, False), (None, False)])
def test_send_session_ask_notification_converts_result_to_bool(
    monkeypatch: pytest.MonkeyPatch, raw: object, expected: bool
) -> None:
    instance = MagicMock()
    instance.send.return_value = raw
    monkeypatch.setattr("refract.notifications.Notify", MagicMock(return_value=instance))
    assert notifications.send_session_ask_notification("question", "p") is expected


async def _sweep_runtime(tmp_path, monkeypatch, *, enabled: bool):
    from refract.config import DaemonConfig
    from refract.config.models import NotificationsConfig
    from refract.runtime import Runtime

    monkeypatch.setattr("refract.runtime.SESSION_ASK_SWEEP_INTERVAL_S", 0.02)
    config = DaemonConfig(home=tmp_path, session_ask_timeout_s=600, notifications=NotificationsConfig(enabled=enabled))
    runtime = Runtime(config)
    await runtime.start()
    return runtime


_QUESTIONS = [{"question": "Secret question text?", "options": [{"label": "A"}], "multiSelect": False}]


@pytest.mark.asyncio
async def test_runtime_sends_one_notification_for_each_due_ask(tmp_path, monkeypatch) -> None:
    import asyncio

    sent: list[tuple[str, str]] = []
    monkeypatch.setattr("refract.runtime.send_session_ask_notification", lambda kind, name: sent.append((kind, name)) or True)
    runtime = await _sweep_runtime(tmp_path, monkeypatch, enabled=True)
    try:
        runtime.session_asks.create_question(session_id="s1", cwd="/work/alpha", questions=_QUESTIONS)
        runtime.session_asks.create_question(session_id="s2", cwd="/work/beta", questions=_QUESTIONS)
        await asyncio.sleep(0.3)
    finally:
        await runtime.close()

    assert sorted(sent) == [("question", "alpha"), ("question", "beta")]
    assert all("Secret" not in text for pair in sent for text in pair)


@pytest.mark.asyncio
async def test_runtime_sends_no_notification_when_notifications_are_disabled(tmp_path, monkeypatch) -> None:
    import asyncio

    sent: list[tuple[str, str]] = []
    monkeypatch.setattr("refract.runtime.send_session_ask_notification", lambda kind, name: sent.append((kind, name)) or True)
    runtime = await _sweep_runtime(tmp_path, monkeypatch, enabled=False)
    try:
        ask = runtime.session_asks.create_question(session_id="s1", cwd="/work/alpha", questions=_QUESTIONS)
        await asyncio.sleep(0.3)
        assert ask.notified is True
    finally:
        await runtime.close()
    assert sent == []


@pytest.mark.asyncio
async def test_a_failing_notification_is_logged_and_the_sweep_continues(tmp_path, monkeypatch, caplog) -> None:
    import asyncio

    calls: list[str] = []

    def failing(kind: str, name: str) -> bool:
        calls.append(name)
        raise RuntimeError("no notification daemon")

    monkeypatch.setattr("refract.runtime.send_session_ask_notification", failing)
    runtime = await _sweep_runtime(tmp_path, monkeypatch, enabled=True)
    try:
        runtime.session_asks.create_question(session_id="s1", cwd="/work/alpha", questions=_QUESTIONS)
        await asyncio.sleep(0.2)
        runtime.session_asks.create_question(session_id="s2", cwd="/work/beta", questions=_QUESTIONS)
        await asyncio.sleep(0.2)
    finally:
        await runtime.close()
    assert calls == ["alpha", "beta"]
    assert "Desktop notification failed" in caplog.text
    assert "Secret" not in caplog.text


@pytest.mark.asyncio
async def test_a_blocked_notification_does_not_stall_the_sweep(tmp_path, monkeypatch) -> None:
    import asyncio
    import threading

    release = threading.Event()
    monkeypatch.setattr("refract.runtime.send_session_ask_notification", lambda kind, name: release.wait(5) or True)
    runtime = await _sweep_runtime(tmp_path, monkeypatch, enabled=True)
    try:
        runtime.session_asks.create_question(session_id="s1", cwd="/work/alpha", questions=_QUESTIONS)
        await asyncio.sleep(0.1)
        other = runtime.session_asks.create_question(session_id="s2", cwd="/work/beta", questions=_QUESTIONS)
        other.deadline = runtime.session_asks._clock() - 1
        await asyncio.sleep(0.2)
        assert other.state == "expired"
    finally:
        release.set()
        await runtime.close()


@pytest.mark.parametrize(("value", "sent"), [("0", 0), (" 0 ", 0), ("1", 3), ("", 3)])
def test_the_notification_switch_turns_every_notification_off(
    monkeypatch: pytest.MonkeyPatch, value: str, sent: int
) -> None:
    notify = MagicMock()
    notify.return_value.send.return_value = True
    monkeypatch.setattr("refract.notifications.Notify", notify)
    monkeypatch.setenv("REFRACT_DESKTOP_NOTIFICATIONS", value)
    assert send_job_notification(_make_job(), "alpha") is True
    assert send_update_notification("9.9.9") is True
    assert notifications.send_session_ask_notification("question", "alpha") is True
    assert notify.return_value.send.call_count == sent
