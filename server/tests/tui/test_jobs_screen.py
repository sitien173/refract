"""Pilot tests for the Jobs tab with a fake daemon client."""

from __future__ import annotations

import pytest

pytest.importorskip("textual")

from textual.widgets import DataTable, Input, RichLog  # noqa: E402

from refract.tui.app import RefractApp  # noqa: E402
from refract.tui.client import ApiError  # noqa: E402
from refract.tui.screens import PromptScreen  # noqa: E402
from refract.tui.screens.jobs import DISCONNECTED, DOWN, JobsPane, parse_filter  # noqa: E402
from tests.tui.support import FakeClient, FakeOps, settle, text  # noqa: E402

SIZE = (160, 45)


async def open_jobs(pilot, job_id: str = "job-1") -> JobsPane:
    pilot.app.query_one("#tabs").active = "tab-jobs"
    pane = pilot.app.query_one(JobsPane)
    pane.query_one("#jobs-table", DataTable).focus()
    await settle(pilot)
    pane.open_job(job_id)
    await settle(pilot)
    return pane


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("", {}),
        ("state=running", {"state": "running"}),
        ("agent=code-review fix login", {"agent": "code-review", "q": "fix login"}),
        ("other=x target=a", {"target": "a", "q": "other=x"}),
    ],
    ids=["empty", "state", "agent-and-text", "unknown-key-is-text"],
)
def test_parse_filter_splits_known_keys_from_text(raw, expected) -> None:
    assert parse_filter(raw) == expected


@pytest.mark.asyncio
async def test_job_list_detail_and_transcript_show_daemon_data() -> None:
    client = FakeClient()
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        pane = await open_jobs(pilot)
        assert pane.query_one("#jobs-table", DataTable).row_count == 1
        assert "Job job-1  state running" in text(pilot, "#job-detail")
        assert [str(line.text) for line in pane.query_one("#job-transcript", RichLog).lines] == [
            "text: hello"
        ]
        assert pane.timer is None


@pytest.mark.asyncio
async def test_filter_input_sends_filters_to_the_jobs_call() -> None:
    client = FakeClient()
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        pane = await open_jobs(pilot)
        field = pane.query_one("#jobs-filter", Input)
        field.value = "state=failed retry"
        field.focus()
        await pilot.press("enter")
        await settle(pilot)
        assert client.calls[-1] == ("jobs", {"state": "failed", "q": "retry"})


@pytest.mark.asyncio
async def test_running_job_transcript_polls_until_terminal() -> None:
    client = FakeClient()
    client.terminal = False
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        pane = await open_jobs(pilot)
        assert pane.timer is not None
        client.output_events.append({"seq": 2, "kind": "text", "data": "more"})
        client.terminal = True
        await pilot.pause(1.3)
        await settle(pilot)
        lines = [str(line.text) for line in pane.query_one("#job-transcript", RichLog).lines]
        assert lines == ["text: hello", "text: more"]
        assert pane.timer is None


@pytest.mark.asyncio
async def test_cancel_key_cancels_the_open_job() -> None:
    client = FakeClient()
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await open_jobs(pilot)
        await pilot.press("x")
        await settle(pilot)
        assert ("cancel", "job-1") in client.calls
        assert text(pilot, "#jobs-message") == "Cancel sent for job job-1. State: cancelled."


@pytest.mark.asyncio
async def test_retry_key_sends_only_from_job() -> None:
    client = FakeClient()
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await open_jobs(pilot)
        await pilot.press("t")
        await settle(pilot)
        assert ("retry", "job-1", None, False) in client.calls
        assert text(pilot, "#jobs-message") == "Retried job job-1 as job job-2."


@pytest.mark.asyncio
async def test_answer_key_sends_the_answer_for_the_pending_question() -> None:
    client = FakeClient()
    client.detail["pending_question"] = {"question_id": "q-1", "text": "Proceed?"}
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await open_jobs(pilot)
        assert "Question: Proceed?" in text(pilot, "#job-detail")
        await pilot.press("a")
        await pilot.pause()
        assert isinstance(app.screen, PromptScreen)
        await pilot.press(*"yes", "enter")
        await settle(pilot)
        assert ("answer", "job-1", "q-1", "yes") in client.calls
        assert text(pilot, "#jobs-message") == "Answer sent for job job-1."


@pytest.mark.asyncio
async def test_expired_answer_shows_invalid_state_and_refetches() -> None:
    client = FakeClient()
    client.detail["pending_question"] = {"question_id": "q-1", "text": "Proceed?"}
    client.errors["answer"] = ApiError(
        409, "invalid_state", "The question expired.", "Refetch the job."
    )
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        pane = await open_jobs(pilot)
        client.detail["pending_question"] = None
        jobs_calls = len([call for call in client.calls if call[0] == "jobs"])
        await pilot.press("a")
        await pilot.pause()
        await pilot.press(*"yes", "enter")
        await settle(pilot)
        message = text(pilot, "#jobs-message")
        assert message.startswith(
            "invalid_state: The question expired. Recovery: Refetch the job."
        )
        assert len([call for call in client.calls if call[0] == "jobs"]) > jobs_calls
        assert pane.detail is not None and pane.detail["pending_question"] is None


@pytest.mark.asyncio
async def test_daemon_down_shows_the_not_running_notice() -> None:
    client = FakeClient()
    client.down = True
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert text(pilot, "#jobs-notice") == DOWN
        assert app.query_one("#jobs-table", DataTable).row_count == 0


@pytest.mark.asyncio
async def test_disconnect_keeps_the_last_jobs_on_screen() -> None:
    client = FakeClient()
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        pane = await open_jobs(pilot)
        client.down = True
        pane.refetch()
        await settle(pilot)
        assert text(pilot, "#jobs-notice") == DISCONNECTED
        assert pane.query_one("#jobs-table", DataTable).row_count == 1
        assert "Job job-1" in text(pilot, "#job-detail")
