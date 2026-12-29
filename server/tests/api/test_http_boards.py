"""Tests for the dashboard board routes."""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.api.support import bb_open_host_job, bb_project, bb_seed_board
from tests.contract import conftest as contract_conftest

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.workerless_daemon


@pytest.mark.asyncio
async def test_daemon_boards_list_detail_diff_and_journal(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        seeded = await bb_seed_board(session, root)
        job_id, _token = await bb_open_host_job(daemon, session, root)
    board_id = seeded["board_id"]

    listing = daemon.http_request("GET", "/dashboard/api/boards")
    assert listing.status == 200 and listing.headers["cache-control"] == "no-store"
    (item,) = listing.json()["boards"]
    assert Path(item.pop("project")).resolve() == root.resolve()
    assert item == {
        "id": board_id, "slug": "wave", "status": "ACTIVE", "current_phase": 1, "updated_at": item["updated_at"],
        "current_phase_title": "One", "phases_done": 0, "phases_total": 2,
    }

    detail = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}")
    assert detail.status == 200
    body = detail.json()
    assert body["board"]["state"] == {"current_phase": 1, "next_action": "Execute Phase 1"}
    assert body["board"]["revision"] == 4  # The host open writes the phase row.
    assert [phase["number"] for phase in body["board"]["phases"]] == [1, 2]
    assert body["board"]["claims"] == {"1": ["a.txt"]}
    assert [checkpoint["id"] for checkpoint in body["checkpoints"]] == [seeded["first"], seeded["second"]]
    assert [post["kind"] for post in body["posts"]] == ["prompt", "note"]
    assert body["next_after"] == body["posts"][-1]["id"]
    assert [job["id"] for job in body["jobs"]] == [job_id]
    page = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}?after={body['posts'][0]['id']}&limit=1").json()
    assert [post["body"] for post in page["posts"]] == ["Done."]
    zero = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}?limit=0")
    assert (zero.status, zero.json()["code"]) == (400, "invalid_request")
    missing = daemon.http_request("GET", "/dashboard/api/boards/missing")
    assert (missing.status, missing.json()["code"]) == (404, "not_found")

    path = f"/dashboard/api/boards/{board_id}/diff?base={seeded['first']}&target={seeded['second']}"
    diff = daemon.http_request("GET", path)
    assert diff.status == 200
    changes = diff.json()
    assert changes["changed"] == [{"path": "a.txt", "status": "modified", "binary": False}]
    assert "-one" in changes["patch"] and "+two" in changes["patch"] and changes["truncated"] is False
    unknown = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}/diff?base=missing&target={seeded['second']}")
    assert (unknown.status, unknown.json()["code"]) == (404, "not_found")

    journal = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}/phases/1/journal")
    assert journal.status == 200 and journal.headers["cache-control"] == "no-store"
    stored = journal.json()
    assert set(stored) == {"phase", "jobs", "posts"}
    assert stored["phase"]["number"] == 1 and stored["phase"]["claims"] == ["a.txt"]
    assert [(job["id"], job["agent"], job["state"], job["target"], job["model"]) for job in stored["jobs"]] == [
        (job_id, "worker", "running", "host", "sonnet"),
    ]
    assert [(post["kind"], post["first_line"], post["mentions"]) for post in stored["posts"]] == [
        ("prompt", "Do **phase one**.", ["phase:1"]),
        ("note", "Done.", ["phase:1"]),
    ]
    assert all("body" not in post for post in stored["posts"])


@pytest.mark.asyncio
async def test_daemon_journal_route_rejects_an_unknown_board_phase_or_a_bad_number(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        seeded = await bb_seed_board(session, root)
    board_id = seeded["board_id"]
    missing = daemon.http_request("GET", "/dashboard/api/boards/missing/phases/1/journal")
    assert (missing.status, missing.json()["code"]) == (404, "not_found")
    unknown = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}/phases/9/journal")
    assert (unknown.status, unknown.json()["code"]) == (404, "not_found")
    for number in ("0", "abc", "-1"):
        bad = daemon.http_request("GET", f"/dashboard/api/boards/{board_id}/phases/{number}/journal")
        assert (bad.status, bad.json()["code"]) == (400, "invalid_request"), number
    foreign = {"Origin": "https://example.invalid"}
    assert daemon.http_request("GET", f"/dashboard/api/boards/{board_id}/phases/1/journal", headers=foreign).status == 403
    assert daemon.http_request("GET", f"/dashboard/api/boards/{board_id}", headers=foreign).status == 403
    assert daemon.http_request("GET", "/dashboard/api/boards", headers=foreign).status == 403
