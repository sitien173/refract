"""Pilot tests for the Events tab."""

from __future__ import annotations

from datetime import datetime

import pytest

pytest.importorskip("textual")

from textual.app import App, ComposeResult
from textual.widgets import RichLog

from refract.tui.app import RefractApp
from refract.tui.screens.events import MAX_LINES, EventsPane
from refract.tui.screens.jobs import DISCONNECTED, DOWN
from tests.tui.support import JOB, LIVE_JOB, FakeClient, FakeOps, settle, text

SIZE = (140, 45)


class EventsHostApp(App[None]):
    def compose(self) -> ComposeResult:
        yield EventsPane()


def log_lines(app: App[None]) -> list[str]:
    return [str(line.text) for line in app.query_one("#events-log", RichLog).lines]


@pytest.mark.asyncio
async def test_events_formats_frames_unknowns_and_resync() -> None:
    app = EventsHostApp()
    async with app.run_test(size=SIZE) as pilot:
        pane = app.query_one(EventsPane)
        assert log_lines(app) == []

        ts = datetime(2026, 12, 8, 9, 5, 7)
        pane.append_event(
            {"job_id": "abcdefghijklmnop", "kind": "running"},
            agent="worker-implement",
            target="codex-1",
            now=ts,
        )
        pane.append_event({"job_id": "job-unknown", "kind": "queued"}, now=ts)
        pane.append_event({"job_id": "", "kind": "resync"}, now=ts)
        await pilot.pause()

        lines = log_lines(app)
        assert len(lines) == 3
        assert lines[0] == "09:05:07  running  abcdefghijkl  worker-implement  codex-1"
        assert lines[1] == "09:05:07  queued  job-unknown  -  -"
        assert lines[2].startswith("09:05:07  resync")
        assert "resync" in lines[2].lower()


@pytest.mark.asyncio
async def test_events_caps_buffer_at_1000_lines() -> None:
    app = EventsHostApp()
    async with app.run_test(size=SIZE) as pilot:
        pane = app.query_one(EventsPane)
        ts = datetime(2026, 12, 8, 12, 0, 0)
        for index in range(MAX_LINES + 25):
            pane.append_event(
                {"job_id": f"job-{index:04d}", "kind": "steps"},
                agent="a",
                target="t",
                now=ts,
            )
        await pilot.pause()

        lines = log_lines(app)
        assert len(lines) == MAX_LINES
        assert "job-0025" in lines[0]
        assert f"job-{MAX_LINES + 24:04d}" in lines[-1]


@pytest.mark.asyncio
async def test_events_down_and_disconnected_notices_keep_existing_lines() -> None:
    app = EventsHostApp()
    async with app.run_test(size=SIZE) as pilot:
        pane = app.query_one(EventsPane)
        pane.disconnected()
        await pilot.pause()
        assert text(pilot, "#events-notice") == DOWN

        pane.connected()
        pane.append_event({"job_id": "job-1", "kind": "running"}, agent="a", target="t")
        await pilot.pause()
        assert text(pilot, "#events-notice") == ""
        assert len(log_lines(app)) == 1

        pane.disconnected()
        await pilot.pause()
        assert text(pilot, "#events-notice") == DISCONNECTED
        assert len(log_lines(app)) == 1


@pytest.mark.asyncio
async def test_app_events_tab_uses_live_and_jobs_cache_for_sse_frames() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [
            {
                **LIVE_JOB,
                "id": "live-job-123456789",
                "agent": "worker-implement",
                "target": "codex-1",
            }
        ],
    }
    client.jobs_list = [
        {
            **JOB,
            "id": "jobs-list-987654321",
            "agent": "code-review",
            "target": "claude-2",
        }
    ]
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await pilot.press("3")
        await pilot.pause()
        assert log_lines(app) == []

        app._on_event({"job_id": "live-job-123456789", "kind": "steps"})
        app._on_event({"job_id": "jobs-list-987654321", "kind": "terminal"})
        app._on_event({"job_id": "unknown-job-0000", "kind": "queued"})
        app._on_event({"job_id": "", "kind": "resync"})
        await pilot.pause()

        lines = log_lines(app)
        assert len(lines) == 4
        assert "steps  live-job-123  worker-implement  codex-1" in lines[0]
        assert "terminal  jobs-list-98  code-review  claude-2" in lines[1]
        assert "queued  unknown-job-  -  -" in lines[2]
        assert "resync" in lines[3]
        assert "resynced" in lines[3].lower()
