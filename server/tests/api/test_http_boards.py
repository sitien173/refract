"""Tests for the dashboard board routes."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace

import pytest
from starlette.applications import Starlette

from refract.api.http import boards as board_routes
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.checkpoints import CheckpointPolicy, capture
from refract.store.database import Database
from tests.contract import conftest as contract_conftest
from tests.test_dashboard_api import (
    api_request,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

POLICY = CheckpointPolicy(max_bytes=1 << 20, max_file_bytes=1 << 20, exclude=())


def _setup(tmp_path: Path):
    root = tmp_path / "project"
    root.mkdir()
    (root / "a.txt").write_text("one\n", encoding="utf-8")
    db = Database(tmp_path / "home" / "refract.db")
    db.upsert_project(project_id="proj", root=root.as_posix())
    board = db.create_board("proj", "wave", [{"number": 1, "title": "One", "files": ["a.txt"], "depends_on": []}])
    db.write_board_state(board.id, 1, state={"current_phase": 1, "next_action": "Execute Phase 1"})
    db.set_claims(board.id, 2, {1: ["a.txt"]}, casefold=False)
    store = db.results_dir.parent / "checkpoints" / "proj"
    first = capture(root, store, POLICY)
    (root / "a.txt").write_text("two\n", encoding="utf-8")
    second = capture(root, store, POLICY)
    base = db.add_checkpoint(board.id, phase=1, label="base", manifest_sha=first.manifest_sha, files=first.files, bytes_=first.bytes)
    target = db.add_checkpoint(board.id, phase=1, label="accepted", manifest_sha=second.manifest_sha, files=second.files, bytes_=second.bytes)
    for kind, body in (("prompt", "Do **phase one**."), ("note", "Done.")):
        db.add_post(board.id, phase=1, author_kind="coordinator", author_job_id=None, kind=kind, body=body, mentions=["phase:1"])
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(database=db))))
    app.state.database = db
    return app, board, base, target, root


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_boards_lists_every_board_with_its_project(tmp_path):
    app, board, _base, _target, root = _setup(tmp_path)
    status, body, headers = await api_request(app, "/dashboard/api/boards", method="GET")
    assert status == 200
    assert headers["cache-control"] == "no-store"
    assert body["boards"] == [{
        "id": board.id, "project": root.as_posix(), "slug": "wave", "status": "ACTIVE", "current_phase": 1,
        "updated_at": body["boards"][0]["updated_at"], "current_phase_title": "One", "phases_done": 0, "phases_total": 1,
    }]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_returns_state_phases_claims_checkpoints_and_a_post_page(tmp_path):
    app, board, base, target, _root = _setup(tmp_path)
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}", method="GET")
    assert status == 200
    assert body["board"]["state"] == {"current_phase": 1, "next_action": "Execute Phase 1"}
    assert body["board"]["revision"] == 3
    assert [phase["number"] for phase in body["board"]["phases"]] == [1]
    assert body["board"]["claims"] == {"1": ["a.txt"]}
    assert [item["id"] for item in body["checkpoints"]] == [base.id, target.id]
    assert [post["kind"] for post in body["posts"]] == ["prompt", "note"]
    assert body["next_after"] == body["posts"][-1]["id"]
    assert body["jobs"] == []
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}?after={body['posts'][0]['id']}&limit=1", method="GET")
    assert [post["body"] for post in body["posts"]] == ["Done."]
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}?limit=0", method="GET")
    assert (status, body["code"]) == (400, "invalid_request")
    status, body, _ = await api_request(app, "/dashboard/api/boards/missing", method="GET")
    assert (status, body["code"]) == (404, "not_found")


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_diff_returns_the_patch_and_cuts_it_at_the_limit(tmp_path, monkeypatch):
    app, board, base, target, _root = _setup(tmp_path)
    path = f"/dashboard/api/boards/{board.id}/diff?base={base.id}&target={target.id}"
    status, body, _ = await api_request(app, path, method="GET")
    assert status == 200
    assert body["changed"] == [{"path": "a.txt", "status": "modified", "binary": False}]
    assert "-one" in body["patch"] and "+two" in body["patch"]
    assert body["truncated"] is False
    monkeypatch.setattr(board_routes, "MAX_PATCH_BYTES", 10)
    status, body, _ = await api_request(app, path, method="GET")
    assert body["truncated"] is True
    assert len(body["patch"].encode("utf-8")) <= 10
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}/diff?base=missing&target={target.id}", method="GET")
    assert (status, body["code"]) == (404, "not_found")


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_journal_route_returns_the_phase_journal_of_the_database(tmp_path):
    app, board, _base, _target, _root = _setup(tmp_path)
    app.state.database.open_host_job(
        job_id="job-host", project_id="proj", agent="worker", session="s", prompt="x", plan_json="{}",
        board_id=board.id, phase=1, model="sonnet",
    )
    status, body, headers = await api_request(app, f"/dashboard/api/boards/{board.id}/phases/1/journal", method="GET")
    assert status == 200
    assert headers["cache-control"] == "no-store"
    assert set(body) == {"phase", "jobs", "posts"}
    assert body["phase"]["number"] == 1
    assert (body["phase"]["base_checkpoint"], body["phase"]["impl_checkpoint"]) == (None, None)
    assert body["phase"]["claims"] == ["a.txt"]
    assert [(job["id"], job["agent"], job["state"], job["target"], job["model"]) for job in body["jobs"]] == [
        ("job-host", "worker", "running", "host", "sonnet"),
    ]
    assert [(post["kind"], post["first_line"], post["mentions"]) for post in body["posts"]] == [
        ("prompt", "Do **phase one**.", ["phase:1"]),
        ("note", "Done.", ["phase:1"]),
    ]
    assert all("body" not in post for post in body["posts"])
    assert body == app.state.database.phase_journal(board.id, 1)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_journal_route_rejects_an_unknown_board_phase_or_a_bad_number(tmp_path):
    app, board, _base, _target, _root = _setup(tmp_path)
    status, body, _ = await api_request(app, "/dashboard/api/boards/missing/phases/1/journal", method="GET")
    assert (status, body["code"]) == (404, "not_found")
    status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}/phases/9/journal", method="GET")
    assert (status, body["code"]) == (404, "not_found")
    for number in ("0", "abc", "-1"):
        status, body, _ = await api_request(app, f"/dashboard/api/boards/{board.id}/phases/{number}/journal", method="GET")
        assert (status, body["code"]) == (400, "invalid_request"), number
    status, _body, _ = await api_request(
        app, f"/dashboard/api/boards/{board.id}/phases/1/journal", method="GET",
        headers=(("Origin", "https://example.invalid"),),
    )
    assert status == 403


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_routes_reject_a_foreign_origin(tmp_path):
    app, board, _base, _target, _root = _setup(tmp_path)
    status, _body, _ = await api_request(
        app, f"/dashboard/api/boards/{board.id}", method="GET", headers=(("Origin", "https://example.invalid"),),
    )
    assert status == 403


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
    assert body["board"]["revision"] == 3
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
