"""Pilot tests for the Overview tab with a fake daemon client."""

from __future__ import annotations

import threading
from typing import Any

import pytest

pytest.importorskip("textual")

from textual.app import App, ComposeResult
from textual.widgets import DataTable, TabbedContent, TabPane

from refract.tui.app import RefractApp
from refract.tui.client import ApiError
from refract.tui.screens import PromptScreen
from refract.tui.screens.jobs import DISCONNECTED, DOWN, JobsPane
from refract.tui.screens.overview import OverviewPane
from tests.tui.support import LIVE_JOB, FakeClient, FakeOps, settle, text

SIZE = (160, 45)


class OverviewHostApp(App[None]):
    """Minimal app hosting Overview and Jobs tabs for isolated OverviewPane tests."""

    def __init__(self, client: FakeClient) -> None:
        super().__init__()
        self.client = client
        self.live_updates: list[tuple[dict[str, Any], list[dict[str, Any]]]] = []

    def compose(self) -> ComposeResult:
        with TabbedContent(initial="tab-overview", id="tabs"):
            with TabPane("Overview", id="tab-overview"):
                yield OverviewPane()
            with TabPane("Jobs", id="tab-jobs"):
                yield JobsPane()

    def update_live_state(self, counts: dict[str, Any], jobs: list[dict[str, Any]]) -> None:
        self.live_updates.append((dict(counts), list(jobs)))


def make_live_job(
    job_id: str,
    *,
    agent: str = "worker-implement",
    target: str = "a",
    model: str | None = "gpt-5",
    project_root: str = "/p",
    started_at: str = "t0",
    steps: list[dict[str, str]] | None = None,
    pending_question: bool = False,
    latest: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    return {
        **LIVE_JOB,
        "id": job_id,
        "agent": agent,
        "target": target,
        "model": model,
        "project_root": project_root,
        "started_at": started_at,
        "steps": steps,
        "pending_question": pending_question,
        "latest": latest if latest is not None else [],
    }


@pytest.mark.asyncio
async def test_overview_renders_table_rows_and_selected_job_detail() -> None:
    client = FakeClient()
    job1 = make_live_job(
        "abcdefghijklmnop",
        agent="worker-implement",
        target="codex-1",
        model="gpt-5",
        project_root="/repo/one",
        started_at="2026-12-08T10:00:00Z",
        steps=[
            {"title": "Read code", "status": "done"},
            {"title": "Write tests", "status": "in_progress"},
        ],
        pending_question=True,
        latest=[
            {"seq": 1, "ts": 1000, "kind": "text", "text": "reading files"},
            {"seq": 2, "ts": 1001, "kind": "tool", "text": "pytest"},
        ],
    )
    job2 = make_live_job(
        "job-2",
        agent="review",
        target="claude-1",
        model="sonnet",
        project_root="/repo/two",
        started_at="2026-12-08T10:01:00Z",
        steps=None,
        pending_question=False,
        latest=[{"seq": 1, "ts": 1002, "kind": "text", "text": "checking diff"}],
    )
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 1, "running": 2},
        "jobs": [job1, job2],
    }

    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        table = pane.query_one("#overview-table", DataTable)
        assert [str(col.label) for col in table.ordered_columns] == [
            "ID",
            "Agent",
            "Target",
            "Model",
            "Steps",
            "Question",
            "Started",
        ]
        assert table.row_count == 2
        assert table.get_row("abcdefghijklmnop") == [
            "abcdefghijkl",
            "worker-implement",
            "codex-1",
            "gpt-5",
            "1/2",
            "yes",
            "2026-12-08T10:00:00Z",
        ]
        assert table.get_row("job-2") == [
            "job-2",
            "review",
            "claude-1",
            "sonnet",
            "-",
            "",
            "2026-12-08T10:01:00Z",
        ]

        detail = text(pilot, "#overview-detail")
        assert "/repo/one" in detail
        assert "Read code" in detail
        assert "done" in detail
        assert "Write tests" in detail
        assert "in_progress" in detail
        assert "text: reading files" in detail
        assert "tool: pytest" in detail

        table.focus()
        await pilot.press("down")
        await pilot.pause()
        assert pane.current_id == "job-2"
        detail2 = text(pilot, "#overview-detail")
        assert "/repo/two" in detail2
        assert "text: checking diff" in detail2


@pytest.mark.asyncio
async def test_overview_shows_truncated_running_count_banner() -> None:
    client = FakeClient()
    jobs = [make_live_job(f"job-{i:02d}") for i in range(50)]
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 4, "running": 63},
        "jobs": jobs,
    }

    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert text(pilot, "#overview-summary") == "50 of 63 running"


@pytest.mark.asyncio
async def test_overview_shows_no_running_jobs_message() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 0},
        "jobs": [],
    }

    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        assert pane.query_one("#overview-table", DataTable).row_count == 0
        assert text(pilot, "#overview-summary") == "No running jobs."
        assert pane.poll_timer is None


@pytest.mark.asyncio
async def test_overview_removes_finished_job_and_moves_selection() -> None:
    client = FakeClient()
    j1 = make_live_job("job-1", project_root="/p1")
    j2 = make_live_job("job-2", project_root="/p2")
    j3 = make_live_job("job-3", project_root="/p3")
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 3},
        "jobs": [j1, j2, j3],
    }

    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        table = pane.query_one("#overview-table", DataTable)
        table.focus()
        await pilot.press("down")
        await pilot.pause()
        assert pane.current_id == "job-2"

        # Remove middle selected job (index 1) -> selection moves to row now at index 1 (job-3).
        client.live_reply = {
            "generated_at": "t2",
            "counts": {"queued": 0, "running": 2},
            "jobs": [j1, j3],
        }
        pane.refetch()
        await settle(pilot)
        assert table.row_count == 2
        assert pane.current_id == "job-3"
        assert table.cursor_row == 1
        assert "/p3" in text(pilot, "#overview-detail")

        # Remove last selected job (index 1) -> selection moves to last remaining row (job-1).
        client.live_reply = {
            "generated_at": "t3",
            "counts": {"queued": 0, "running": 1},
            "jobs": [j1],
        }
        pane.refetch()
        await settle(pilot)
        assert table.row_count == 1
        assert pane.current_id == "job-1"
        assert table.cursor_row == 0
        assert "/p1" in text(pilot, "#overview-detail")


@pytest.mark.asyncio
async def test_overview_merges_frames_within_half_second_into_one_fetch() -> None:
    client = FakeClient()
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        before = len([call for call in client.calls if call == ("live",)])

        for _ in range(5):
            pane.schedule_refetch()
        await pilot.pause(0.15)
        assert len([call for call in client.calls if call == ("live",)]) == before

        await pilot.pause(0.55)
        await settle(pilot)
        after = len([call for call in client.calls if call == ("live",)])
        assert after == before + 1


@pytest.mark.asyncio
async def test_overview_polls_every_two_seconds_while_running_and_stops_when_idle() -> None:
    client = FakeClient()
    job1 = make_live_job(
        "job-1",
        latest=[{"seq": 1, "ts": 1000, "kind": "text", "text": "first"}],
    )
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [job1],
    }

    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        assert pane.poll_timer is not None
        before = len([call for call in client.calls if call == ("live",)])

        client.live_reply = {
            "generated_at": "t2",
            "counts": {"queued": 0, "running": 1},
            "jobs": [
                make_live_job(
                    "job-1",
                    latest=[{"seq": 2, "ts": 1001, "kind": "text", "text": "updated output"}],
                )
            ],
        }
        await pilot.pause(2.3)
        await settle(pilot)
        assert len([call for call in client.calls if call == ("live",)]) > before
        assert "text: updated output" in text(pilot, "#overview-detail")
        assert pane.poll_timer is not None

        # Stop polling once no job runs.
        client.live_reply = {
            "generated_at": "t3",
            "counts": {"queued": 0, "running": 0},
            "jobs": [],
        }
        pane.refetch()
        await settle(pilot)
        assert pane.poll_timer is None


@pytest.mark.asyncio
async def test_overview_never_runs_two_live_requests_at_once() -> None:
    entered = threading.Event()
    release = threading.Event()
    lock = threading.Lock()
    active = 0
    max_active = 0

    class BlockingClient(FakeClient):
        def live(self) -> dict[str, Any]:
            nonlocal active, max_active
            with lock:
                active += 1
                max_active = max(max_active, active)
            if len([call for call in self.calls if call == ("live",)]) == 0:
                entered.set()
                release.wait(timeout=5.0)
            try:
                return super().live()
            finally:
                with lock:
                    active -= 1

    client = BlockingClient()
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        assert entered.wait(timeout=5.0)
        pane = app.query_one(OverviewPane)
        pane.refetch()
        pane.refetch()
        release.set()
        await settle(pilot)
        assert max_active == 1
        assert len([call for call in client.calls if call == ("live",)]) == 2


@pytest.mark.asyncio
async def test_overview_cancel_and_retry_keys_use_shared_actions_and_refetch() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        pane.query_one("#overview-table", DataTable).focus()

        live_before = len([call for call in client.calls if call == ("live",)])
        await pilot.press("x")
        await settle(pilot)
        assert ("cancel", "job-1") in client.calls
        assert text(pilot, "#overview-message") == "Cancel sent for job job-1. State: cancelled."
        assert len([call for call in client.calls if call == ("live",)]) > live_before

        live_before = len([call for call in client.calls if call == ("live",)])
        await pilot.press("t")
        await settle(pilot)
        assert ("retry", "job-1", None, False) in client.calls
        assert text(pilot, "#overview-message") == "Retried job job-1 as job job-2."
        assert len([call for call in client.calls if call == ("live",)]) > live_before


@pytest.mark.asyncio
async def test_overview_answer_key_fetches_job_detail_and_submits_answer() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1", pending_question=True)],
    }
    client.detail["pending_question"] = {"question_id": "q-9", "text": "Ship it?"}
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        pane.query_one("#overview-table", DataTable).focus()

        await pilot.press("a")
        await settle(pilot)
        assert ("job", "job-1") in client.calls
        assert isinstance(app.screen, PromptScreen)
        await pilot.press(*"yes", "enter")
        await settle(pilot)
        assert ("answer", "job-1", "q-9", "yes") in client.calls
        assert text(pilot, "#overview-message") == "Answer sent for job job-1."


@pytest.mark.asyncio
async def test_overview_answer_invalid_state_shows_recovery_and_refetches() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1", pending_question=True)],
    }
    client.detail["pending_question"] = {"question_id": "q-9", "text": "Ship it?"}
    client.errors["answer"] = ApiError(
        409, "invalid_state", "The question expired.", "Refetch the job."
    )
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        pane.query_one("#overview-table", DataTable).focus()
        live_before = len([call for call in client.calls if call == ("live",)])

        await pilot.press("a")
        await settle(pilot)
        await pilot.press(*"yes", "enter")
        await settle(pilot)
        assert text(pilot, "#overview-message") == (
            "invalid_state: The question expired. Recovery: Refetch the job. Refetching the job."
        )
        assert len([call for call in client.calls if call == ("live",)]) > live_before


@pytest.mark.asyncio
async def test_overview_answer_without_pending_question_warns_user() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1", pending_question=False)],
    }
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        pane.query_one("#overview-table", DataTable).focus()
        await pilot.pause()
        job_calls_before = len([call for call in client.calls if call[0] == "job"])

        await pilot.press("a")
        await settle(pilot)
        assert text(pilot, "#overview-message") == "This job has no pending question."
        assert len([call for call in client.calls if call[0] == "job"]) == job_calls_before


@pytest.mark.asyncio
async def test_overview_enter_opens_selected_job_on_jobs_tab() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        pane.query_one("#overview-table", DataTable).focus()

        await pilot.press("enter")
        await settle(pilot)
        assert app.query_one("#tabs", TabbedContent).active == "tab-jobs"
        jobs_pane = app.query_one(JobsPane)
        assert jobs_pane.current_id == "job-1"
        assert "Job job-1" in text(pilot, "#job-detail")


@pytest.mark.asyncio
async def test_overview_api_error_shows_describe_and_keeps_rows() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        client.errors["live"] = ApiError(503, "runtime_unavailable", "Not ready.", "Retry later.")
        pane.refetch()
        await settle(pilot)
        assert (
            text(pilot, "#overview-notice")
            == "runtime_unavailable: Not ready. Recovery: Retry later."
        )
        assert pane.query_one("#overview-table", DataTable).row_count == 1


@pytest.mark.asyncio
async def test_overview_daemon_down_and_disconnect_notices() -> None:
    client = FakeClient()
    client.down = True
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert text(pilot, "#overview-notice") == DOWN
        assert app.query_one("#overview-table", DataTable).row_count == 0

    client2 = FakeClient()
    client2.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app2 = OverviewHostApp(client2)
    async with app2.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app2.query_one(OverviewPane)
        assert pane.poll_timer is not None
        client2.down = True
        pane.refetch()
        await settle(pilot)
        assert text(pilot, "#overview-notice") == DISCONNECTED
        assert pane.query_one("#overview-table", DataTable).row_count == 1
        assert pane.poll_timer is None


@pytest.mark.asyncio
async def test_overview_stops_poll_timer_on_unmount() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 0, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app = OverviewHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(OverviewPane)
        assert pane.poll_timer is not None
    assert pane.poll_timer is None


@pytest.mark.asyncio
async def test_app_overview_sse_merge_reconnect_and_status_counts() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 2, "running": 1},
        "jobs": [make_live_job("job-1")],
    }
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert (
            text(pilot, "#app-status")
            == "Daemon: running  Endpoint: 127.0.0.1:8765  Running: 1  Queued: 2"
        )

        # Several SSE frames within 0.5 s merge into one /live fetch.
        before = len([call for call in client.calls if call == ("live",)])
        for kind in ("steps", "running", "question"):
            app._on_event({"job_id": "job-1", "kind": kind})
        await pilot.pause(0.15)
        assert len([call for call in client.calls if call == ("live",)]) == before
        await pilot.pause(0.55)
        await settle(pilot)
        assert len([call for call in client.calls if call == ("live",)]) == before + 1

        # Reconnect triggers an immediate /live refetch and refreshes counts.
        app._disconnected()
        await pilot.pause()
        assert text(pilot, "#overview-notice") == DISCONNECTED
        client.live_reply = {
            "generated_at": "t2",
            "counts": {"queued": 0, "running": 0},
            "jobs": [],
        }
        app._connected()
        await settle(pilot)
        assert text(pilot, "#overview-notice") == ""
        assert text(pilot, "#overview-summary") == "No running jobs."
        assert (
            text(pilot, "#app-status")
            == "Daemon: running  Endpoint: 127.0.0.1:8765  Running: 0  Queued: 0"
        )

