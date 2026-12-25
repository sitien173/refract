"""Tests for the board jobs, job titles, and host flags that the dashboard reads."""

from __future__ import annotations

import pytest

from refract.store.job_titles import MAX_TITLE_CHARS, error_head, job_title
from tests.api.test_http_boards import _setup
from tests.contract import conftest as contract_conftest
from tests.test_dashboard_api import (
    api_request,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


@pytest.mark.python_only
def test_job_title_names_the_board_phase_else_the_first_prompt_line():
    assert job_title("wave", 2, "Store", "anything") == "wave · Phase 2: Store"
    assert job_title("wave", 3, None, None) == "wave · Phase 3"
    assert job_title(None, None, None, "\n\n## Fix the   login form\nmore") == "Fix the login form"
    assert job_title(None, None, None, "```py\n- [x] Review the diff") == "[x] Review the diff"
    assert job_title(None, None, None, "   \n") is None
    long = job_title(None, None, None, "word " * 40)
    assert long is not None and len(long) == MAX_TITLE_CHARS and long.endswith("…")


@pytest.mark.python_only
def test_error_head_keeps_the_first_line_and_cuts_it():
    assert error_head("\nTarget exited with code 2\ntraceback") == "Target exited with code 2"
    assert error_head("") is None
    assert len(error_head("x" * 500) or "") == 200


@pytest.mark.asyncio
@pytest.mark.python_only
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
        "title", "backend_session_id",
    }
    assert (body["jobs"][0]["title"], body["jobs"][0]["backend_session_id"]) == ("wave · Phase 1: One", None)

    summaries, _cursor = db.job_summaries(limit=10)
    assert [(item["id"], item["title"], item["host"]) for item in summaries] == [("job-host", "wave · Phase 1: One", True)]
    detail = db.job_detail("job-host")
    assert detail is not None and (detail["title"], detail["host"]) == ("wave · Phase 1: One", True)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_jobs_and_job_detail_carry_the_newest_recorded_worker_session(tmp_path):
    app, board, _base, _target, _root = _setup(tmp_path)
    db = app.state.database
    db.create_job(
        job_id="job-w", project_id="proj", agent="worker", profile="default", prompt="x", plan_json="{}",
        session="s", board_id=board.id, phase=1,
    )
    db.start_job("job-w")
    db.begin_attempt("job-w", "t1", "initial", backend_session_id="sess-a")
    db.begin_attempt("job-w", "t1", "retry")
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}", method="GET")
    assert status == 200
    assert [(job["id"], job["title"], job["backend_session_id"]) for job in body["jobs"]] == [
        ("job-w", "wave · Phase 1: One", "sess-a"),
    ]
    detail = db.job_detail("job-w")
    assert detail is not None and detail["backend_session_id"] == "sess-a"
    assert [item["backend_session_id"] for item in detail["attempts"]] == ["sess-a", None]


@pytest.mark.asyncio
async def test_daemon_board_detail_lists_the_host_job_and_job_reads_carry_title_and_host(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        seeded = await bb_seed_board(session, root)
        job_id, _token = await bb_open_host_job(daemon, session, root)
    detail = daemon.http_request("GET", f"/dashboard/api/boards/{seeded['board_id']}").json()
    assert [(job["id"], job["phase"], job["agent"], job["state"]) for job in detail["jobs"]] == [(job_id, 1, "worker", "running")]
    assert set(detail["jobs"][0]) == {
        "id", "phase", "agent", "state", "failure_kind", "created_at", "started_at", "finished_at", "updated_at", "target", "model",
        "title", "backend_session_id",
    }
    assert (detail["jobs"][0]["title"], detail["jobs"][0]["backend_session_id"]) == ("wave · Phase 1: One", None)

    listing = daemon.http_request("GET", "/dashboard/api/jobs").json()
    items = listing["items"] if "items" in listing else listing["jobs"]
    assert [(item["id"], item["title"], item["host"]) for item in items] == [(job_id, "wave · Phase 1: One", True)]
    job = daemon.http_request("GET", f"/dashboard/api/jobs/{job_id}").json()
    assert (job["title"], job["host"]) == ("wave · Phase 1: One", True)
