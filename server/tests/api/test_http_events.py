"""`GET /dashboard/api/events`: the loopback and origin guards, and the stream of a real daemon."""

from __future__ import annotations

import http.client
import json

import pytest

from tests.api.support import (
    bb_close_host_job,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
)
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import ContractDaemon

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

_EVENTS = "/dashboard/api/events"


@pytest.mark.parametrize(
    "headers",
    [
        {"Origin": "http://evil.example"},
        {"Origin": "http://127.0.0.1:9"},
        {"Origin": "null"},
        {"Sec-Fetch-Site": "cross-site"},
        {"Sec-Fetch-Site": "same-site"},
    ],
)
def test_daemon_events_rejects_foreign_origin_and_cross_site(
    daemon: ContractDaemon, headers: dict[str, str]
) -> None:
    response = daemon.http_request("GET", _EVENTS, headers=headers)

    assert response.status == 403
    assert response.json()["code"] == "csrf_rejected"


def test_daemon_events_rejects_a_foreign_host(daemon: ContractDaemon) -> None:
    response = daemon.http_request("GET", _EVENTS, headers={"Host": "evil.example:8765"})

    assert response.status == 403
    assert response.json()["code"] == "forbidden"


@pytest.mark.parametrize("variant", ["no-headers", "same-origin-fetch", "same-origin-origin"])
def test_daemon_events_streams_connected_first_with_the_sse_headers(
    daemon: ContractDaemon, variant: str
) -> None:
    headers = {
        "no-headers": {},
        "same-origin-fetch": {"Sec-Fetch-Site": "same-origin"},
        "same-origin-origin": {"Origin": f"http://127.0.0.1:{daemon.port}"},
    }[variant]
    conn = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=10)
    try:
        conn.request("GET", _EVENTS, headers=headers)
        response = conn.getresponse()
        assert response.status == 200
        assert response.getheader("Content-Type", "").startswith("text/event-stream")
        assert response.getheader("Cache-Control") == "no-store"
        assert response.getheader("X-Accel-Buffering") == "no"
        assert response.read(len(b": connected\n\n")) == b": connected\n\n"
    finally:
        conn.close()


@pytest.mark.asyncio
async def test_daemon_events_delivers_a_signal_published_right_after_the_response_starts(
    daemon: ContractDaemon, tmp_path
) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        conn = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=10)
        try:
            conn.request("GET", _EVENTS)
            response = conn.getresponse()
            assert response.status == 200
            job_id, _token = await bb_open_host_job(daemon, session, root)
            bb_close_host_job(daemon, job_id, "succeeded", "done")
            seen = []
            while (job_id, "terminal") not in seen:
                line = response.readline().decode("utf-8")
                assert line, seen
                if line.startswith("data: "):
                    frame = json.loads(line.removeprefix("data: "))
                    seen.append((frame["job_id"], frame["kind"]))
        finally:
            conn.close()
