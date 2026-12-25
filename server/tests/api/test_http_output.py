"""Dashboard read routes: the removed `/retry` route and the `/output` cursor."""

from __future__ import annotations

import json

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import (
    ContractDaemon,
    call_tool_json,
    wait_for_job,
)
from tests.test_dashboard_api import api_request, valid_headers
from tests.test_runtime_v3 import _run, _runtime

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_retry_route_is_gone() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState()))

    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-1/retry", headers=valid_headers())

    assert status == 404 and body["code"] == "not_found"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_output_stops_at_events_committed(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        job = await _run(runtime, project)
        runtime.database.append_stream(job.id, [{"kind": "text", "data": {"n": 1}}, {"kind": "text", "data": {"n": 2}}])
        # A line written past the committed count, as after a crash between the write and the commit.
        with runtime.database.stream_path(job.id).open("a", encoding="utf-8") as handle:
            handle.write(json.dumps({"kind": "text", "data": {"n": 3}}) + "\n")
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, body, _ = await api_request(app, f"/dashboard/api/jobs/{job.id}/output", method="GET")

        committed = runtime.database.job_record(job.id)["events_committed"]
        assert status == 200
        assert body["next"] == body["events"][-1]["seq"] == committed
        assert [event["seq"] for event in body["events"]][-2:] == [committed - 1, committed]
        assert all(event.get("data", {}).get("n") != 3 for event in body["events"])
        assert body["has_more"] is False and body["available"] is True

        status, body, _ = await api_request(
            app, f"/dashboard/api/jobs/{job.id}/output?after={committed}", method="GET"
        )
        assert status == 200 and body["events"] == [] and body["next"] == committed
    finally:
        await runtime.close()


def _browser_headers(daemon: ContractDaemon) -> dict[str, str]:
    return {
        "Origin": f"http://127.0.0.1:{daemon.port}",
        "X-Refract-Dashboard": "1",
        "Content-Type": "application/json",
    }


def test_daemon_retry_route_is_gone(daemon: ContractDaemon) -> None:
    response = daemon.http_request(
        "POST", "/dashboard/api/jobs/job-1/retry", body={}, headers=_browser_headers(daemon)
    )

    assert response.status == 404
    assert response.json()["code"] == "not_found"


def test_daemon_output_of_an_unknown_job_is_404(daemon: ContractDaemon) -> None:
    response = daemon.http_request("GET", "/dashboard/api/jobs/nope/output")

    assert response.status == 404
    assert response.json()["code"] == "unknown_job"


@pytest.mark.asyncio
async def test_daemon_output_cursor_and_after_validation(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session, "submit", {"path": str(daemon.repo), "agent": "advise", "prompt": "Output check"}
        )
        job_id = submitted["job"]["id"]
        await wait_for_job(session, job_id, timeout_s=15)
    committed = daemon.query_db("SELECT events_committed FROM jobs WHERE id = ?", (job_id,))[0]["events_committed"]

    response = await daemon.async_http_request("GET", f"/dashboard/api/jobs/{job_id}/output")
    body = response.json()
    assert response.status == 200
    assert body["next"] == body["events"][-1]["seq"] == committed
    assert body["has_more"] is False and body["available"] is True
    assert body["terminal"] is True and body["state"] == "succeeded"

    response = await daemon.async_http_request("GET", f"/dashboard/api/jobs/{job_id}/output?after={committed}")
    assert response.status == 200
    assert response.json()["events"] == [] and response.json()["next"] == committed

    for after, message in (("x", "after must be an integer"), ("-1", "after must be a non-negative integer")):
        response = await daemon.async_http_request("GET", f"/dashboard/api/jobs/{job_id}/output?after={after}")
        assert response.status == 400
        assert response.json()["code"] == "invalid_request"
        assert response.json()["error"] == message
