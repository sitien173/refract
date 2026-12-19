"""Tests for the worker board routes and the dashboard mentions route."""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import quote

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.scheduling.asks import AskRegistry
from refract.scheduling.hub import Hub
from refract.store.boards import MAX_POST_BYTES
from refract.store.database import Database
from tests.test_dashboard_api import api_request

PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]


def _setup(tmp_path: Path):
    db = Database(tmp_path / "refract.db")
    db.upsert_project(project_id="proj", root=tmp_path.as_posix())
    board = db.create_board("proj", "wave", PHASES)
    other = db.create_board("proj", "other", PHASES[:1])
    hub = Hub()
    registry = AskRegistry(db, hub)
    tokens = {}
    for job_id, board_id, phase in (("job-1", board.id, 1), ("job-2", board.id, 2), ("job-free", None, None)):
        db.create_job(
            job_id=job_id, project_id="proj", agent="impl", profile="p", prompt="work", plan_json="{}",
            session="wave", fresh=True, board_id=board_id, phase=phase,
        )
        tokens[job_id] = registry.issue_token(job_id)
    runtime = SimpleNamespace(database=db, hub=hub, ask_registry=registry)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    return app, db, hub, board, other, tokens


async def _post(app, route: str, payload: dict, **kwargs):
    return await api_request(app, route, method="POST", body=json.dumps(payload).encode("utf-8"), **kwargs)


@pytest.mark.asyncio
async def test_prompt_returns_the_latest_prompt_of_the_job_phase(tmp_path):
    app, db, _hub, board, _other, tokens = _setup(tmp_path)
    status, body, _ = await _post(app, "/board/prompt", {"token": tokens["job-1"]})
    assert (status, body["code"]) == (404, "not_found")
    for text in ("first prompt", "second prompt"):
        db.add_post(board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body=text, mentions=[])
    db.add_post(board.id, phase=2, author_kind="coordinator", author_job_id=None, kind="prompt", body="phase two", mentions=[])
    status, body, _ = await _post(app, "/board/prompt", {"token": tokens["job-1"]})
    assert status == 200
    assert (body["board"], body["phase"], body["post"]["body"]) == ("wave", 1, "second prompt")
    status, body, _ = await _post(app, "/board/prompt", {"token": tokens["job-2"]})
    assert body["post"]["body"] == "phase two"


@pytest.mark.asyncio
async def test_routes_reject_bad_tokens_foreign_clients_and_unbound_jobs(tmp_path):
    app, _db, _hub, _board, _other, tokens = _setup(tmp_path)
    for route in ("/board/prompt", "/board/read", "/board/post"):
        status, body, _ = await _post(app, route, {"token": "unknown"})
        assert (status, body["code"]) == (403, "forbidden")
        status, body, _ = await _post(app, route, {})
        assert (status, body["code"]) == (400, "invalid_request")
        status, body, _ = await _post(app, route, {"token": tokens["job-free"]})
        assert (status, body["code"]) == (409, "invalid_state")
        status, _body, _ = await _post(app, route, {"token": tokens["job-1"]}, client_host="192.0.2.10")
        assert status == 403


@pytest.mark.asyncio
async def test_post_limits_kinds_size_and_token_and_redacts_the_body(tmp_path):
    app, db, hub, board, _other, tokens = _setup(tmp_path)
    token = tokens["job-1"]
    with hub.subscribe() as subscription:
        for kind in ("prompt", "review", "decision", "status"):
            status, body, _ = await _post(app, "/board/post", {"token": token, "kind": kind, "body": "x"})
            assert (status, body["code"]) == (400, "invalid_request"), kind
        status, _body, _ = await _post(app, "/board/post", {"token": token, "kind": "note", "body": "x" * (MAX_POST_BYTES + 1)})
        assert status == 400
        status, body, _ = await _post(app, "/board/post", {"token": token, "kind": "note", "body": f"leak {token}"})
        assert status == 400
        assert token not in json.dumps(body)
        status, _body, _ = await _post(app, "/board/post", {"token": token, "kind": "note", "body": "x", "mentions": ["phase:9"]})
        assert status == 400
        assert db.posts(board.id) == []
        status, body, _ = await _post(app, "/board/post", {
            "token": token, "kind": "message", "body": "api_key=abc123 done", "mentions": ["phase:2"],
            "author_kind": "coordinator", "phase": 2,
        })
        assert status == 200
        assert body["post"]["phase"] == 1
        assert await subscription.wait(1.0)
        assert ("", "board") in subscription.drain()
    stored = db.posts(board.id)
    assert [(post.author_kind, post.author_job_id, post.phase, post.body) for post in stored] == [
        ("job", "job-1", 1, "api_key=[REDACTED] done"),
    ]


@pytest.mark.asyncio
async def test_read_shows_only_the_job_board_and_mentions_advance_a_cursor(tmp_path):
    app, db, _hub, board, other, tokens = _setup(tmp_path)
    db.add_post(other.id, phase=1, author_kind="coordinator", author_job_id=None, kind="note", body="other board", mentions=["all"])

    def coordinator(body: str, mentions: list[str]) -> int:
        return db.add_post(board.id, phase=None, author_kind="coordinator", author_job_id=None, kind="message", body=body, mentions=mentions).id

    coordinator("to phase two", ["phase:2"])
    coordinator("to impl", ["role:impl"])
    coordinator("to job", ["job:job-2"])
    coordinator("to all", ["all"])
    coordinator("to review", ["role:review"])
    db.add_post(board.id, phase=2, author_kind="job", author_job_id="job-2", kind="message", body="own", mentions=["all"])
    status, body, _ = await _post(app, "/board/read", {"token": tokens["job-1"]})
    assert status == 200
    assert "other board" not in [post["body"] for post in body["posts"]]
    assert len(body["posts"]) == 6
    status, body, _ = await _post(app, "/board/read", {"token": tokens["job-2"], "mentions": True})
    assert [post["body"] for post in body["posts"]] == ["to phase two", "to impl", "to job", "to all"]
    status, body, _ = await _post(app, "/board/read", {"token": tokens["job-2"], "mentions": True})
    assert body["posts"] == []
    coordinator("later", ["phase:2"])
    status, body, _ = await _post(app, "/board/read", {"token": tokens["job-2"], "mentions": True})
    assert [post["body"] for post in body["posts"]] == ["later"]
    status, body, _ = await _post(app, "/board/read", {"token": tokens["job-1"], "after": -1})
    assert status == 400


@pytest.mark.asyncio
async def test_mentions_route_starts_at_the_newest_post_and_returns_coordinator_mentions(tmp_path):
    app, db, _hub, board, _other, _tokens = _setup(tmp_path)
    db.add_post(board.id, phase=1, author_kind="job", author_job_id="job-1", kind="note", body="old", mentions=["role:coordinator"])
    root = quote(tmp_path.as_posix(), safe="")
    status, body, _ = await api_request(app, f"/dashboard/api/mentions?root={root}", method="GET")
    assert status == 200
    assert body == {"posts": [], "newest": 1}
    db.add_post(board.id, phase=2, author_kind="job", author_job_id="job-2", kind="message", body="other", mentions=["phase:1"])
    db.add_post(board.id, phase=2, author_kind="job", author_job_id="job-2", kind="message", body="need\n" + "x" * 200, mentions=["role:coordinator"])
    status, body, _ = await api_request(app, f"/dashboard/api/mentions?root={root}&after=1", method="GET")
    assert body["newest"] == 3
    assert body["posts"] == [
        {"board": "wave", "id": 3, "phase": 2, "kind": "message", "author": "job:job-2", "head": "need " + "x" * 115},
    ]
    status, body, _ = await api_request(app, f"/dashboard/api/mentions?root={root}&after=x", method="GET")
    assert status == 400
    missing = quote((tmp_path / "missing").as_posix(), safe="")
    status, body, _ = await api_request(app, f"/dashboard/api/mentions?root={missing}&after=0", method="GET")
    assert body == {"posts": [], "newest": 0}
