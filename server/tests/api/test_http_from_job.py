"""`POST /dashboard/api/jobs` with `from_job`: the same path and error codes as the MCP `submit` tool."""

from __future__ import annotations

import json
import sqlite3

import pytest

from tests.api.support import (
    bb_browser_headers,
    bb_call,
    bb_close_host_job,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
    configured_daemon,
)
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import wait_for_job
from tests.harness import ERROR_CODES

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

_JOBS = "/dashboard/api/jobs"


def _post(daemon, payload):
    return daemon.http_request("POST", _JOBS, body=payload, headers=bb_browser_headers(daemon))


async def _run(mcp_session, root, agent="advise", prompt="original", **extra):
    submitted = await bb_call(mcp_session, "submit", {"path": str(root), "agent": agent, "prompt": prompt, **extra})
    job_id = submitted["job"]["id"]
    await wait_for_job(mcp_session, job_id, timeout_s=30)
    return job_id


def _row(daemon, job_id):
    return daemon.query_db("SELECT * FROM jobs WHERE id = ?", (job_id,))[0]


@pytest.mark.asyncio
async def test_daemon_from_job_rejects_malformed_bodies_an_unknown_job_and_a_host_job_source(daemon, tmp_path):
    root = bb_project(tmp_path)
    headers = bb_browser_headers(daemon)
    for payload in ({}, {"from_job": ""}, {"from_job": 7}, {"from_job": "x", "target": 3}, {"from_job": "x", "fresh": "yes"}, []):
        rejected = daemon.http_request("POST", _JOBS, body=payload, headers=headers)
        assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), payload
    no_header = daemon.http_request("POST", _JOBS, body={"from_job": "x"}, headers={"Origin": headers["Origin"]})
    assert no_header.status == 403
    unknown = daemon.http_request("POST", _JOBS, body={"from_job": "no-such-job"}, headers=headers)
    assert (unknown.status, unknown.json()["code"]) == (404, "unknown_job")
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        host_id, _token = await bb_open_host_job(daemon, session, root)
        running = daemon.http_request("POST", _JOBS, body={"from_job": host_id}, headers=headers)
        assert (running.status, running.json()["code"]) == (400, "invalid_request")
        bb_close_host_job(daemon, host_id, "failed")
    closed = daemon.http_request("POST", _JOBS, body={"from_job": host_id}, headers=headers)
    assert (closed.status, closed.json()["code"]) == (400, "invalid_request")


@pytest.mark.asyncio
async def test_daemon_from_job_queues_a_copy_and_target_and_fresh_override_the_source(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        source = await _run(session, root)
        response = _post(daemon, {"from_job": source})
        body = response.json()
        assert response.status == 200
        assert body["from_job"] == source and body["state"] == "queued" and body["job_id"] != source
        assert response.headers["cache-control"] == "no-store"
        await wait_for_job(session, body["job_id"], timeout_s=30)
        copy = _row(daemon, body["job_id"])
        assert (copy["from_job"], copy["state"], copy["prompt"]) == (source, "succeeded", "original")

        response = _post(daemon, {"from_job": source, "target": "claude-secondary", "fresh": True})
        assert response.status == 200
        job_id = response.json()["job_id"]
        await wait_for_job(session, job_id, timeout_s=30)
    row = _row(daemon, job_id)
    used = daemon.query_db("SELECT target FROM attempts WHERE job_id = ? ORDER BY seq", (job_id,))
    assert ([attempt["target"] for attempt in used], row["fresh"]) == (["claude-secondary"], 1)


@pytest.mark.asyncio
async def test_daemon_from_job_error_codes_match_submit(tmp_path):
    breaker = "max_jobs = 4\nbreaker_failure_threshold = 1\nbreaker_base_cooldown_s = 120"
    root = bb_project(tmp_path)
    with configured_daemon(tmp_path, ("max_jobs = 4", breaker)) as daemon:
        async with daemon.mcp_session() as session:
            source = await _run(session, root)
            seen = {"unknown_job": _post(daemon, {"from_job": "no-such-job"})}

            database = sqlite3.connect(daemon.db_path, timeout=10.0)
            try:
                with database:
                    database.execute("UPDATE jobs SET state = 'running' WHERE id = ?", (source,))
                seen["invalid_state"] = _post(daemon, {"from_job": source})
                with database:
                    database.execute("UPDATE jobs SET state = 'succeeded' WHERE id = ?", (source,))
            finally:
                database.close()

            seen["invalid_request"] = _post(daemon, {"from_job": source, "target": "nope"})
            await _run(session, root, prompt="E2E_MODE=transient")
            seen["targets_unavailable"] = _post(daemon, {"from_job": source})

    assert {code: response.status for code, response in seen.items()} == {
        "unknown_job": 404, "invalid_state": 409, "invalid_request": 400, "targets_unavailable": 503,
    }
    for code, response in seen.items():
        assert response.json()["code"] == code and code in ERROR_CODES
    assert int(seen["targets_unavailable"].headers["retry-after"]) >= 1


@pytest.mark.parametrize(
    ("extra", "message"),
    [
        ({"prompt": "new work"}, "prompt"),
        ({"agent": "advise"}, "agent"),
        ({"workflow": "advise"}, "no longer accepts workflow"),
        ({"profile": "fast"}, "profile"),
        ({"session": "s"}, "session"),
        ({"prompt": "p", "session": "s"}, "prompt, session"),
        ({"bogus": 1}, "bogus"),
    ],
)
def test_daemon_from_job_rejects_conflicting_and_unknown_fields(daemon, extra, message):
    response = _post(daemon, {"from_job": "x", **extra})
    assert (response.status, response.json()["code"]) == (400, "invalid_request")
    assert message in response.json()["error"]


@pytest.mark.asyncio
@pytest.mark.parametrize("field", ["prompt", "agent", "profile", "session"])
async def test_daemon_from_job_conflict_rule_matches_mcp_submit(daemon, tmp_path, field):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        source = await _run(session, root, agent="review", session="src")

        async def mcp(value):
            response = await session.call_tool("submit", {"path": str(root), "from_job": source, field: value})
            payload = json.loads(response.content[0].text)
            return bool(response.is_error), payload["code"] if response.is_error else ""

        def http(value):
            response = _post(daemon, {"from_job": source, field: value})
            return response.status != 200, response.json()["code"] if response.status != 200 else ""

        assert http("") == await mcp("") == (False, "")
        assert http("x") == await mcp("x") == (True, "invalid_request")


@pytest.mark.asyncio
async def test_daemon_from_job_retry_keeps_review_of_exclusion_and_rejects_pinned_excluded_target(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        worker = await _run(session, root, agent="worker", prompt="build it")
        review = await _run(session, root, agent="review", prompt="review it", review_of=[worker])

        pinned = _post(daemon, {"from_job": review, "target": "claude-primary"})
        assert (pinned.status, pinned.json()["code"]) == (400, "invalid_request")
        assert "claude-secondary" in pinned.json()["error"]

        # No independent target follows claude-secondary, because claude-primary wrote the reviewed work.
        unpinned = _post(daemon, {"from_job": review})
        assert (unpinned.status, unpinned.json()["code"]) == (503, "targets_unavailable")

        independent = _post(daemon, {"from_job": review, "target": "claude-secondary"})
        assert independent.status == 200
        retried = independent.json()["job_id"]
        await wait_for_job(session, retried, timeout_s=30)
    row = _row(daemon, retried)
    assert row["state"] == "succeeded"
    plan = json.loads(row["plan_json"])
    assert plan["review_of"] == [worker]
    assert plan["excluded_targets"] == ["claude-primary"]
