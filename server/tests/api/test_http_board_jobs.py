"""Tests for the board jobs, job titles, and host flags that the dashboard reads."""

from __future__ import annotations

import pytest

from refract.store.job_titles import MAX_TITLE_CHARS, error_head, job_title
from tests.api.test_http_boards import _setup
from tests.test_dashboard_api import api_request


def test_job_title_names_the_board_phase_else_the_first_prompt_line():
    assert job_title("wave", 2, "Store", "anything") == "wave · Phase 2: Store"
    assert job_title("wave", 3, None, None) == "wave · Phase 3"
    assert job_title(None, None, None, "\n\n## Fix the   login form\nmore") == "Fix the login form"
    assert job_title(None, None, None, "```py\n- [x] Review the diff") == "[x] Review the diff"
    assert job_title(None, None, None, "   \n") is None
    long = job_title(None, None, None, "word " * 40)
    assert long is not None and len(long) == MAX_TITLE_CHARS and long.endswith("…")


def test_error_head_keeps_the_first_line_and_cuts_it():
    assert error_head("\nTarget exited with code 2\ntraceback") == "Target exited with code 2"
    assert error_head("") is None
    assert len(error_head("x" * 500) or "") == 200


@pytest.mark.asyncio
async def test_board_detail_lists_the_board_jobs_and_job_reads_carry_title_and_host(tmp_path):
    app, board, _base, _target, _root = _setup(tmp_path)
    db = app.state.database
    db.open_host_job(
        job_id="job-host", project_id="proj", agent="worker", session="s", prompt="x", plan_json="{}",
        board_id=board.id, phase=1, model="sonnet",
    )
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}", method="GET")
    assert status == 200
    assert [(job["id"], job["phase"], job["agent"], job["state"]) for job in body["jobs"]] == [("job-host", 1, "worker", "running")]
    assert set(body["jobs"][0]) == {
        "id", "phase", "agent", "state", "failure_kind", "created_at", "started_at", "finished_at", "updated_at", "target", "model",
    }

    summaries, _cursor = db.job_summaries(limit=10)
    assert [(item["id"], item["title"], item["host"]) for item in summaries] == [("job-host", "wave · Phase 1: One", True)]
    detail = db.job_detail("job-host")
    assert detail is not None and (detail["title"], detail["host"]) == ("wave · Phase 1: One", True)
