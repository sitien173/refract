"""Tests for the board jobs, job titles, and host flags that the dashboard reads."""

from __future__ import annotations

import sqlite3

import pytest

from tests.api.support import bb_call, bb_open_host_job, bb_project, bb_seed_board
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import wait_for_job

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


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


@pytest.mark.asyncio
async def test_daemon_board_jobs_and_job_detail_carry_the_newest_recorded_worker_session(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        seeded = await bb_seed_board(session, root)
        submitted = await bb_call(session, "submit", {
            "path": str(root), "agent": "worker", "prompt": "work", "session": "wave", "phase": 1,
        })
        job_id = submitted["job"]["id"]
        await wait_for_job(session, job_id, timeout_s=30)
    # A first attempt with a recorded session, then a retry that recorded none.
    database = sqlite3.connect(daemon.db_path, timeout=10.0)
    try:
        with database:
            database.execute("UPDATE attempts SET backend_session_id = 'sess-a' WHERE job_id = ?", (job_id,))
            columns = [row[1] for row in database.execute("PRAGMA table_info(attempts)") if row[1] != "id"]
            last = database.execute("SELECT MAX(id) FROM attempts WHERE job_id = ?", (job_id,)).fetchone()[0]
            values = ["NULL" if name == "backend_session_id" else name for name in columns]
            values[columns.index("seq")] = "seq + 1"
            database.execute(
                f"INSERT INTO attempts ({', '.join(columns)}) SELECT {', '.join(values)} FROM attempts WHERE id = ?",
                (last,),
            )
    finally:
        database.close()
    board = daemon.http_request("GET", f"/dashboard/api/boards/{seeded['board_id']}").json()
    assert [(job["id"], job["title"], job["backend_session_id"]) for job in board["jobs"]] == [
        (job_id, "wave · Phase 1: One", "sess-a"),
    ]
    detail = daemon.http_request("GET", f"/dashboard/api/jobs/{job_id}").json()
    assert detail["backend_session_id"] == "sess-a"
    assert [item["backend_session_id"] for item in detail["attempts"]] == ["sess-a", None]
