"""Tests for the periodic daemon UpdateNotifier timer task."""

from __future__ import annotations

import ast
import asyncio
import json
import logging
import threading
import time
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from refract import notifications, updater
from refract.config import DaemonConfig
from refract.config.models import NotificationsConfig
from refract.runtime import Runtime
from refract.scheduling.updates import (
    UPDATE_INITIAL_DELAY_S,
    UPDATE_POLL_INTERVAL_S,
    UpdateNotifier,
)


def _write_update_cache(home: Path, latest_version: str | None, *, checked_at: float = 1e12) -> None:
    home.mkdir(parents=True, exist_ok=True)
    payload = {
        "schema": 1,
        "checked_at": checked_at,
        "latest_version": latest_version,
        "update_available": latest_version is not None,
    }
    updater.write_cache(home / updater.CACHE_NAME, payload)


def test_update_notifier_defaults_and_no_store_imports() -> None:
    assert UPDATE_INITIAL_DELAY_S == 15.0
    assert UPDATE_POLL_INTERVAL_S == 3600.0

    src = Path(updater.__file__).resolve().parent / "scheduling" / "updates.py"
    tree = ast.parse(src.read_text(encoding="utf-8"), filename=str(src))
    imported: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imported.update(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module:
            imported.add(node.module)
    assert not any(name.startswith("refract.store") for name in imported)


@pytest.mark.asyncio
async def test_update_notifier_sends_one_notice_per_version_off_loop(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    home = tmp_path / "home"
    _write_update_cache(home, "2.6.0")
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    loop = asyncio.get_running_loop()
    loop_thread = threading.get_ident()
    run_threads: list[int] = []
    sent_messages: list[tuple[str, str]] = []
    first_sent = asyncio.Event()
    second_sent = asyncio.Event()
    extra_after_first = asyncio.Event()
    extra_after_second = asyncio.Event()
    runs_after_first = 0
    runs_after_second = 0

    def fake_run_check(*, now: Any = None, home: Path | None = None) -> int:
        nonlocal runs_after_first, runs_after_second
        assert home == tmp_path / "home"
        run_threads.append(threading.get_ident())
        if len(sent_messages) >= 1:
            runs_after_first += 1
            if runs_after_first >= 3:
                loop.call_soon_threadsafe(extra_after_first.set)
        if len(sent_messages) >= 2:
            runs_after_second += 1
            if runs_after_second >= 2:
                loop.call_soon_threadsafe(extra_after_second.set)
        return 0

    class FakeNotify:
        def __init__(self) -> None:
            self.application_name = ""
            self.title = ""
            self.message = ""

        def send(self, *, block: bool = True) -> bool:
            sent_messages.append((self.title, self.message))
            if len(sent_messages) == 1:
                loop.call_soon_threadsafe(first_sent.set)
            elif len(sent_messages) == 2:
                loop.call_soon_threadsafe(second_sent.set)
            return True

    monkeypatch.setattr(updater, "run_check", fake_run_check)
    monkeypatch.setattr(notifications, "Notify", FakeNotify)

    notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=0.005)
    notifier.start()
    task = notifier.task
    assert task is not None
    try:
        await asyncio.wait_for(first_sent.wait(), timeout=5.0)
        await asyncio.wait_for(extra_after_first.wait(), timeout=5.0)
        assert sent_messages == [
            ("Refract update available", "Refract 2.6.0 is available. Run: refract update"),
        ]
        assert all(tid != loop_thread for tid in run_threads)
        notified = json.loads((home / updater.NOTIFIED_NAME).read_text(encoding="utf-8"))
        assert notified["notified_version"] == "2.6.0"

        _write_update_cache(home, "2.7.0")
        await asyncio.wait_for(second_sent.wait(), timeout=5.0)
        await asyncio.wait_for(extra_after_second.wait(), timeout=5.0)
        assert sent_messages == [
            ("Refract update available", "Refract 2.6.0 is available. Run: refract update"),
            ("Refract update available", "Refract 2.7.0 is available. Run: refract update"),
        ]
    finally:
        await notifier.stop()
    assert task.done()
    assert notifier.task is None


@pytest.mark.asyncio
async def test_update_notifier_skips_notice_and_claim_when_notifications_off_then_notifies_when_on(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    home = tmp_path / "home"
    _write_update_cache(home, "2.6.0")
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    loop = asyncio.get_running_loop()
    enabled = False
    calls = 0
    two_runs_off = asyncio.Event()
    notified_once = asyncio.Event()
    sent_versions: list[str] = []

    def fake_run_check(*, now: Any = None, home: Path | None = None) -> int:
        nonlocal calls
        calls += 1
        if calls >= 2:
            loop.call_soon_threadsafe(two_runs_off.set)
        return 0

    def fake_send(version: str) -> bool:
        sent_versions.append(version)
        loop.call_soon_threadsafe(notified_once.set)
        return True

    monkeypatch.setattr(updater, "run_check", fake_run_check)
    monkeypatch.setattr(notifications, "send_update_notification", fake_send)

    notifier = UpdateNotifier(home, lambda: enabled, initial_delay_s=0.0, interval_s=0.005)
    notifier.start()
    try:
        await asyncio.wait_for(two_runs_off.wait(), timeout=5.0)
        assert sent_versions == []
        assert not (home / updater.NOTIFIED_NAME).exists()

        enabled = True
        await asyncio.wait_for(notified_once.wait(), timeout=5.0)
        assert sent_versions == ["2.6.0"]
        assert (home / updater.NOTIFIED_NAME).is_file()
    finally:
        await notifier.stop()


@pytest.mark.asyncio
async def test_update_notifier_does_not_call_run_check_when_disabled_by_env(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    home = tmp_path / "home"
    _write_update_cache(home, "2.6.0")
    monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", "1")
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    loop = asyncio.get_running_loop()
    real_disabled = updater.update_check_disabled
    checks = 0
    two_checks = asyncio.Event()
    run_check_calls: list[Path | None] = []
    sent_versions: list[str] = []

    def spy_disabled() -> bool:
        nonlocal checks
        result = real_disabled()
        checks += 1
        if checks >= 2:
            loop.call_soon_threadsafe(two_checks.set)
        return result

    monkeypatch.setattr(updater, "update_check_disabled", spy_disabled)
    monkeypatch.setattr(
        updater,
        "run_check",
        lambda *, now=None, home=None: run_check_calls.append(home) or 0,
    )
    monkeypatch.setattr(
        notifications,
        "send_update_notification",
        lambda version: sent_versions.append(version) or True,
    )

    notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=0.005)
    notifier.start()
    try:
        await asyncio.wait_for(two_checks.wait(), timeout=5.0)
        assert run_check_calls == []
        assert sent_versions == []
        assert not (home / updater.NOTIFIED_NAME).exists()
    finally:
        await notifier.stop()


@pytest.mark.asyncio
async def test_update_notifier_continues_after_run_exception_and_logs_warning(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    home = tmp_path / "home"
    _write_update_cache(home, "2.6.0")
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    loop = asyncio.get_running_loop()
    attempts = 0
    notified = asyncio.Event()
    sent_versions: list[str] = []

    def flaky_run_check(*, now: Any = None, home: Path | None = None) -> int:
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise RuntimeError("transient check failure")
        return 0

    def fake_send(version: str) -> bool:
        sent_versions.append(version)
        loop.call_soon_threadsafe(notified.set)
        return True

    monkeypatch.setattr(updater, "run_check", flaky_run_check)
    monkeypatch.setattr(notifications, "send_update_notification", fake_send)

    notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=0.005)
    with caplog.at_level(logging.WARNING, logger="refract.runtime"):
        notifier.start()
        try:
            await asyncio.wait_for(notified.wait(), timeout=5.0)
        finally:
            await notifier.stop()

    assert attempts >= 2
    assert sent_versions == ["2.6.0"]
    assert "transient check failure" in caplog.text
    assert any(record.levelno == logging.WARNING for record in caplog.records)


@pytest.mark.asyncio
async def test_update_notifier_logs_warning_and_keeps_claim_when_send_fails_or_raises(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    home = tmp_path / "home"
    _write_update_cache(home, "2.6.0")
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    loop = asyncio.get_running_loop()
    runs_after_first = 0
    runs_after_second = 0
    first_attempted = asyncio.Event()
    second_attempted = asyncio.Event()
    extra_after_first = asyncio.Event()
    extra_after_second = asyncio.Event()
    send_attempts: list[str] = []

    def fake_run_check(*, now: Any = None, home: Path | None = None) -> int:
        nonlocal runs_after_first, runs_after_second
        if len(send_attempts) >= 1:
            runs_after_first += 1
            if runs_after_first >= 2:
                loop.call_soon_threadsafe(extra_after_first.set)
        if len(send_attempts) >= 2:
            runs_after_second += 1
            if runs_after_second >= 2:
                loop.call_soon_threadsafe(extra_after_second.set)
        return 0

    def failing_send(version: str) -> bool:
        send_attempts.append(version)
        if version == "2.6.0":
            loop.call_soon_threadsafe(first_attempted.set)
            raise RuntimeError("notifypy boom")
        loop.call_soon_threadsafe(second_attempted.set)
        return False

    monkeypatch.setattr(updater, "run_check", fake_run_check)
    monkeypatch.setattr(notifications, "send_update_notification", failing_send)

    notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=0.005)
    with caplog.at_level(logging.WARNING, logger="refract.runtime"):
        notifier.start()
        try:
            await asyncio.wait_for(first_attempted.wait(), timeout=5.0)
            await asyncio.wait_for(extra_after_first.wait(), timeout=5.0)
            _write_update_cache(home, "2.7.0")
            await asyncio.wait_for(second_attempted.wait(), timeout=5.0)
            await asyncio.wait_for(extra_after_second.wait(), timeout=5.0)
        finally:
            await notifier.stop()

    assert send_attempts == ["2.6.0", "2.7.0"]
    notified = json.loads((home / updater.NOTIFIED_NAME).read_text(encoding="utf-8"))
    assert notified["notified_version"] == "2.7.0"
    assert "notifypy boom" in caplog.text
    desktop_warnings = [
        record
        for record in caplog.records
        if record.levelno == logging.WARNING
        and "desktop notification" in record.message.lower()
    ]
    assert len(desktop_warnings) >= 2


@pytest.mark.asyncio
async def test_update_notifier_stop_returns_immediately_while_run_blocks(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    home = tmp_path / "home"
    entered = threading.Event()
    release = threading.Event()

    def blocking_run_check(*, now: Any = None, home: Path | None = None) -> int:
        entered.set()
        release.wait(timeout=10.0)
        return 0

    monkeypatch.setattr(updater, "run_check", blocking_run_check)

    notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=60.0)
    notifier.start()
    task = notifier.task
    assert task is not None
    try:
        assert await asyncio.to_thread(entered.wait, 5.0)
        started = time.monotonic()
        await notifier.stop()
        elapsed = time.monotonic() - started
        assert elapsed < 1.0
        assert task.done()
        assert notifier.task is None
    finally:
        release.set()


def test_update_notifier_stop_does_not_block_asyncio_run_shutdown(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    home = tmp_path / "home"
    entered = threading.Event()
    release = threading.Event()
    threads: list[threading.Thread] = []

    def blocking_check_once(self: UpdateNotifier) -> None:
        threads.append(threading.current_thread())
        entered.set()
        release.wait(timeout=4.0)

    monkeypatch.setattr(UpdateNotifier, "_check_once", blocking_check_once)

    async def run_and_stop() -> None:
        notifier = UpdateNotifier(home, lambda: True, initial_delay_s=0.0, interval_s=60.0)
        notifier.start()
        deadline = time.monotonic() + 5.0
        while not entered.is_set():
            assert time.monotonic() < deadline, "Timed out waiting for _check_once to start"
            await asyncio.sleep(0.01)
        await notifier.stop()

    try:
        started = time.monotonic()
        asyncio.run(run_and_stop())
        elapsed = time.monotonic() - started
        assert elapsed < 2.0
        assert len(threads) == 1
        assert threads[0].daemon is True
        assert threads[0].name == "refract-update-check"
    finally:
        release.set()
        for thread in threads:
            thread.join(timeout=2.0)


@pytest.mark.asyncio
async def test_update_notifier_waits_initial_delay_and_handles_stop_before_start(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[Path | None] = []
    monkeypatch.setattr(
        updater,
        "run_check",
        lambda *, now=None, home=None: calls.append(home) or 0,
    )

    notifier = UpdateNotifier(tmp_path / "home", lambda: True)
    await notifier.stop()
    notifier.start()
    first_task = notifier.task
    notifier.start()
    assert notifier.task is first_task
    await asyncio.sleep(0.02)
    await notifier.stop()
    assert calls == []
    assert notifier.task is None


@pytest.mark.asyncio
async def test_runtime_constructs_update_notifier_with_home_and_live_catalog(
    tmp_path: Path,
) -> None:
    home = tmp_path / "home"
    runtime = Runtime(DaemonConfig(home=home))
    try:
        notifier = getattr(runtime, "update_notifier", None)
        assert isinstance(notifier, UpdateNotifier)
        assert notifier.home == home
        assert notifier._initial_delay_s == UPDATE_INITIAL_DELAY_S
        assert notifier._interval_s == UPDATE_POLL_INTERVAL_S
        assert notifier._notifications_enabled() is False

        runtime.catalogs.current = replace(
            runtime.catalogs.current,
            notifications=NotificationsConfig(enabled=True),
        )
        assert notifier._notifications_enabled() is True
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_runtime_start_and_close_order_for_update_notifier(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime = Runtime(DaemonConfig(home=tmp_path / "home"))
    started = False
    try:
        notifier = getattr(runtime, "update_notifier", None)
        assert isinstance(notifier, UpdateNotifier)

        events: list[str] = []
        orig_retention_start = runtime.retention.start
        orig_notifier_start = notifier.start
        orig_retention_stop = runtime.retention.stop
        orig_notifier_stop = notifier.stop
        orig_scheduler_close = runtime.scheduler.close

        def record_retention_start() -> None:
            events.append("retention.start")
            orig_retention_start()

        def record_notifier_start() -> None:
            events.append("update_notifier.start")
            orig_notifier_start()

        async def record_retention_stop() -> None:
            events.append("retention.stop")
            await orig_retention_stop()

        async def record_notifier_stop() -> None:
            events.append("update_notifier.stop")
            await orig_notifier_stop()

        async def record_scheduler_close() -> None:
            events.append("scheduler.close")
            await orig_scheduler_close()

        monkeypatch.setattr(runtime.retention, "start", record_retention_start)
        monkeypatch.setattr(notifier, "start", record_notifier_start)
        monkeypatch.setattr(runtime.retention, "stop", record_retention_stop)
        monkeypatch.setattr(notifier, "stop", record_notifier_stop)
        monkeypatch.setattr(runtime.scheduler, "close", record_scheduler_close)

        await runtime.start()
        started = True
        task = notifier.task
        assert task is not None
        assert not task.done()
    finally:
        await runtime.close()

    assert started
    assert task is not None and task.done()
    assert notifier.task is None
    assert events == [
        "retention.start",
        "update_notifier.start",
        "retention.stop",
        "update_notifier.stop",
        "scheduler.close",
    ]
