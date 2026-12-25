"""Tests for the worker board routes and the dashboard mentions route."""

from __future__ import annotations

import asyncio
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
from tests.contract import conftest as contract_conftest
from tests.test_dashboard_api import (
    api_request,
    bb_call,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
    bb_worker_post,
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]


def _setup(tmp_path: Path):
    db = Database(tmp_path / "refract.db")
    db.upsert_project(project_id="proj", root=tmp_path.as_posix())
    board = db.create_board("proj", "wave", PHASES)
    other = db.create_board("proj", "other", PHASES[:1])
    deps = db.create_board("proj", "deps", [
        {"number": 1, "title": "One", "files": ["d1"], "depends_on": []},
        {"number": 2, "title": "Two", "files": ["d2"], "depends_on": []},
        {"number": 3, "title": "Three", "files": ["d3"], "depends_on": [1, 2]},
        {"number": 4, "title": "Four", "files": ["d4"], "depends_on": []},
    ])
    hub = Hub()
    registry = AskRegistry(db, hub)
    tokens = {}
    for job_id, board_id, phase in (
        ("job-1", board.id, 1), ("job-2", board.id, 2), ("job-3", deps.id, 3), ("job-free", None, None),
    ):
        db.create_job(
            job_id=job_id, project_id="proj", agent="worker", profile="p", prompt="work", plan_json="{}",
            session="wave", fresh=True, board_id=board_id, phase=phase,
        )
        tokens[job_id] = registry.issue_token(job_id)
    runtime = SimpleNamespace(database=db, hub=hub, ask_registry=registry)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    return app, db, hub, board, other, tokens


async def _post(app, route: str, payload: dict, **kwargs):
    return await api_request(app, route, method="POST", body=json.dumps(payload).encode("utf-8"), **kwargs)


@pytest.mark.asyncio
@pytest.mark.python_only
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
@pytest.mark.python_only
async def test_routes_reject_bad_tokens_foreign_clients_and_unbound_jobs(tmp_path):
    app, _db, _hub, _board, _other, tokens = _setup(tmp_path)
    for route in ("/board/prompt", "/board/context", "/board/post"):
        status, body, _ = await _post(app, route, {"token": "unknown"})
        assert (status, body["code"]) == (403, "forbidden")
        status, body, _ = await _post(app, route, {})
        assert (status, body["code"]) == (400, "invalid_request")
        status, body, _ = await _post(app, route, {"token": tokens["job-free"]})
        assert (status, body["code"]) == (409, "invalid_state")
        status, _body, _ = await _post(app, route, {"token": tokens["job-1"]}, client_host="192.0.2.10")
        assert status == 403


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_post_limits_kinds_size_and_token_and_redacts_the_body(tmp_path):
    app, db, hub, board, _other, tokens = _setup(tmp_path)
    token = tokens["job-1"]
    with hub.subscribe() as subscription:
        for kind in ("prompt", "review", "decision", "status", "journal", "result", "question", "answer"):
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


def _add(db, board_id: str, phase: int | None, kind: str, body: str, mentions=(), job: str | None = None) -> int:
    return db.add_post(
        board_id, phase=phase, author_kind="coordinator" if job is None else "job", author_job_id=job, kind=kind,
        body=body, mentions=list(mentions),
    ).id


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_context_returns_the_pack_once_then_only_newer_posts(tmp_path):
    app, db, _hub, _board, other, tokens = _setup(tmp_path)
    deps = db.board("proj", "deps")
    _add(db, other.id, None, "decision", "other board decision", ["all"])
    _add(db, deps.id, None, "decision", "global decision")
    _add(db, deps.id, 3, "decision", "own phase decision")
    _add(db, deps.id, 1, "decision", "phase one decision")
    _add(db, deps.id, 1, "result", "old result one")
    _add(db, deps.id, 1, "result", "new result one")
    _add(db, deps.id, 2, "result", "result two")
    _add(db, deps.id, 3, "result", "own result")
    _add(db, deps.id, 4, "result", "unrelated result")
    _add(db, deps.id, 3, "note", "own note")
    _add(db, deps.id, 1, "note", "mentions phase three", ["phase:3"])
    _add(db, deps.id, 2, "message", "mentions worker role", ["role:worker"])
    _add(db, deps.id, 4, "message", "mentions job and all", ["job:job-3", "all"])
    _add(db, deps.id, 4, "message", "mentions review role", ["role:review"])
    _add(db, deps.id, 3, "note", "own note to own phase", ["phase:3"])
    own = _add(db, deps.id, 3, "note", "from the job itself", ["phase:3"], job="job-3")
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert status == 200
    assert body["board"] == "deps"
    assert body["more"] is False
    assert [post["body"] for post in body["posts"]] == [
        "global decision", "own phase decision", "new result one", "result two", "mentions phase three",
        "mentions worker role", "mentions job and all", "own note to own phase",
    ]
    assert "board_id" not in body["posts"][0]
    assert db.last_read(deps.id, "job:job-3") == own
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert (status, body["posts"], body["more"]) == (200, [], False)
    _add(db, deps.id, 3, "note", "ignored later note")
    _add(db, deps.id, 2, "result", "newer result two")
    _add(db, deps.id, 1, "decision", "later phase one decision")
    _add(db, deps.id, None, "decision", "later global decision")
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert [post["body"] for post in body["posts"]] == ["newer result two", "later global decision"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_context_pages_at_50_posts_and_reports_more(tmp_path):
    app, db, _hub, _board, _other, tokens = _setup(tmp_path)
    deps = db.board("proj", "deps")
    for index in range(55):
        _add(db, deps.id, None, "decision", f"decision {index}")
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert status == 200
    assert (len(body["posts"]), body["more"]) == (50, True)
    assert body["posts"][0]["body"] == "decision 0"
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert (len(body["posts"]), body["more"]) == (5, False)
    assert body["posts"][0]["body"] == "decision 50"
    status, body, _ = await _post(app, "/board/context", {"token": tokens["job-3"]})
    assert (body["posts"], body["more"]) == ([], False)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_read_route_is_removed(tmp_path):
    app, _db, _hub, _board, _other, tokens = _setup(tmp_path)
    status, _body, _ = await _post(app, "/board/read", {"token": tokens["job-1"]})
    assert status == 404


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_routes_renew_a_host_token_lease(tmp_path):
    _app, db, hub, board, _other, _tokens = _setup(tmp_path)
    now = [0.0]
    registry = AskRegistry(db, hub, clock=lambda: now[0])
    token = registry.issue_token("job-1", lease_s=100)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(
        database=db, hub=hub, ask_registry=registry,
    ))))
    db.add_post(board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body="go", mentions=[])
    for step, route in ((60.0, "/board/prompt"), (120.0, "/board/context"), (210.0, "/board/prompt")):
        now[0] = step
        status, _body, _ = await _post(app, route, {"token": token})
        assert status == 200, route
    now[0] = 400.0
    status, body, _ = await _post(app, "/board/context", {"token": token})
    assert (status, body["code"]) == (403, "forbidden")


@pytest.mark.asyncio
@pytest.mark.python_only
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


async def _eventually(check, timeout_s: float = 5.0) -> None:
    deadline = asyncio.get_running_loop().time() + timeout_s
    while not check():
        assert asyncio.get_running_loop().time() < deadline, "condition not reached"
        await asyncio.sleep(0.01)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_registry_writes_question_and_answer_posts_for_a_board_job_only(tmp_path):
    _app, db, hub, board, _other, _tokens = _setup(tmp_path)
    registry = AskRegistry(db, hub)
    token = registry.issue_token("job-1")
    free_token = registry.issue_token("job-free")
    for job_id in ("job-1", "job-free"):
        db.start_job(job_id)
    with hub.subscribe() as subscription:
        asking = asyncio.create_task(registry.ask(token, "Which file?", 5))
        free_asking = asyncio.create_task(registry.ask(free_token, "Which free file?", 5))
        await _eventually(lambda: db.open_question("job-1") is not None and db.open_question("job-free") is not None)
        await asyncio.sleep(0.05)
        assert ("", "board") in subscription.drain()
        [question] = db.posts(board.id, kind="question")
        assert (question.author_kind, question.author_job_id, question.phase, question.body, question.mentions) == (
            "job", "job-1", 1, "Which file?", (),
        )
        assert registry.deliver_answer("job-1", "stale", expected_question_id="0") is False
        assert db.posts(board.id, kind="answer") == []
        assert registry.deliver_answer("job-1", "one.py", author_kind="user") is True
        assert registry.deliver_answer("job-free", "free.py") is True
        assert (await asking, await free_asking) == ("one.py", "free.py")
        await asyncio.sleep(0.05)
        assert ("", "board") in subscription.drain()
    [answer] = db.posts(board.id, kind="answer")
    assert (answer.author_kind, answer.author_job_id, answer.phase, answer.body, answer.mentions) == (
        "user", None, 1, "one.py", ("job:job-1",),
    )
    assert [post.kind for post in db.posts(board.id)] == ["question", "answer"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_registry_redacts_the_job_token_from_the_question_and_its_post(tmp_path):
    _app, db, hub, board, _other, _tokens = _setup(tmp_path)
    registry = AskRegistry(db, hub)
    token = registry.issue_token("job-1")
    db.start_job("job-1")
    text = f"Is {token} the key? Again {token}."
    asking = asyncio.create_task(registry.ask(token, text, 5))
    await _eventually(lambda: db.open_question("job-1") is not None)
    stored = db.open_question("job-1")["text"]
    [question] = db.posts(board.id, kind="question")
    for seen in (stored, question.body):
        assert token not in seen
        assert seen == "Is [redacted] the key? Again [redacted]."
    assert registry.deliver_answer("job-1", "no") is True
    assert await asking == "no"


async def _bb_worker(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        seeded = await bb_seed_board(session, root)
        job_id, token = await bb_open_host_job(daemon, session, root)
    return root, seeded, job_id, token


@pytest.mark.asyncio
async def test_daemon_worker_routes_reject_bad_tokens_and_a_removed_route(daemon, tmp_path):
    _root, _seeded, _job_id, token = await _bb_worker(daemon, tmp_path)
    for route in ("/board/prompt", "/board/context", "/board/post"):
        unknown = bb_worker_post(daemon, route, {"token": "unknown"})
        assert (unknown.status, unknown.json()["code"]) == (403, "forbidden"), route
        absent = bb_worker_post(daemon, route, {})
        assert (absent.status, absent.json()["code"]) == (400, "invalid_request"), route
        for raw in (b"", b"[]", b"{not json"):
            malformed = daemon.http_request("POST", route, body=raw, headers={"Content-Type": "application/json"})
            assert (malformed.status, malformed.json()["code"]) == (400, "invalid_request"), (route, raw)
    assert bb_worker_post(daemon, "/board/read", {"token": token}).status == 404


@pytest.mark.asyncio
async def test_daemon_prompt_returns_the_latest_prompt_of_the_phase_and_context_then_only_newer_posts(daemon, tmp_path):
    _root, seeded, _job_id, token = await _bb_worker(daemon, tmp_path)
    prompt = bb_worker_post(daemon, "/board/prompt", {"token": token})
    assert prompt.status == 200
    body = prompt.json()
    assert (body["board"], body["phase"], body["post"]["body"]) == ("wave", 1, "Do **phase one**.")
    async with daemon.mcp_session() as session:
        await bb_call(session, "board_post", {**seeded["base"], "kind": "prompt", "body": "second prompt", "phase": 1})
        await bb_call(session, "board_post", {**seeded["base"], "kind": "prompt", "body": "phase two", "phase": 2})
        await bb_call(session, "board_post", {**seeded["base"], "kind": "decision", "body": "global decision"})
    assert bb_worker_post(daemon, "/board/prompt", {"token": token}).json()["post"]["body"] == "second prompt"

    context = bb_worker_post(daemon, "/board/context", {"token": token})
    assert context.status == 200
    pack = context.json()
    assert pack["board"] == "wave" and pack["more"] is False
    bodies = [post["body"] for post in pack["posts"]]
    assert "global decision" in bodies and "Done." in bodies and "phase two" not in bodies
    again = bb_worker_post(daemon, "/board/context", {"token": token}).json()
    assert (again["posts"], again["more"]) == ([], False)
    async with daemon.mcp_session() as session:
        await bb_call(session, "board_post", {**seeded["base"], "kind": "decision", "body": "later decision"})
    later = bb_worker_post(daemon, "/board/context", {"token": token}).json()
    assert [post["body"] for post in later["posts"]] == ["later decision"]


@pytest.mark.asyncio
async def test_daemon_post_limits_kinds_size_and_token_and_redacts_the_body(daemon, tmp_path):
    _root, seeded, job_id, token = await _bb_worker(daemon, tmp_path)
    for kind in ("prompt", "review", "decision", "status", "journal", "result", "question", "answer"):
        rejected = bb_worker_post(daemon, "/board/post", {"token": token, "kind": kind, "body": "x"})
        assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), kind
    assert bb_worker_post(daemon, "/board/post", {"token": token, "kind": "note", "body": "x" * (MAX_POST_BYTES + 1)}).status == 400
    leaking = bb_worker_post(daemon, "/board/post", {"token": token, "kind": "note", "body": f"leak {token}"})
    assert leaking.status == 400 and token not in leaking.body.decode("utf-8")
    phase = bb_worker_post(daemon, "/board/post", {"token": token, "kind": "note", "body": "x", "mentions": ["phase:9"]})
    assert phase.status == 400
    posted = bb_worker_post(daemon, "/board/post", {
        "token": token, "kind": "message", "body": "api_key=abc123 done", "mentions": ["phase:2"],
        "author_kind": "coordinator", "phase": 2,
    })
    assert posted.status == 200
    assert posted.json()["post"]["phase"] == 1
    stored = daemon.http_request("GET", f"/dashboard/api/boards/{seeded['board_id']}").json()["posts"]
    mine = [post for post in stored if post["kind"] == "message"]
    assert [(post["author_kind"], post["author_job_id"], post["phase"], post["body"]) for post in mine] == [
        ("job", job_id, 1, "api_key=[REDACTED] done"),
    ]
    assert [post["kind"] for post in stored] == ["prompt", "note", "message"]


@pytest.mark.asyncio
async def test_daemon_mentions_route_starts_at_the_newest_post_and_returns_coordinator_mentions(daemon, tmp_path):
    root, _seeded, _job_id, token = await _bb_worker(daemon, tmp_path)
    quoted = quote(root.as_posix(), safe="")
    first = daemon.http_request("GET", f"/dashboard/api/mentions?root={quoted}")
    assert first.status == 200
    newest = first.json()["newest"]
    assert first.json()["posts"] == [] and newest >= 2
    assert bb_worker_post(daemon, "/board/post", {"token": token, "kind": "message", "body": "other", "mentions": ["phase:1"]}).status == 200
    assert bb_worker_post(daemon, "/board/post", {
        "token": token, "kind": "message", "body": "need\n" + "x" * 200, "mentions": ["role:coordinator"],
    }).status == 200
    found = daemon.http_request("GET", f"/dashboard/api/mentions?root={quoted}&after={newest}").json()
    assert found["newest"] == newest + 2
    assert [(post["board"], post["phase"], post["kind"], post["head"]) for post in found["posts"]] == [
        ("wave", 1, "message", "need " + "x" * 115),
    ]
    assert found["posts"][0]["author"].startswith("job:")
    assert daemon.http_request("GET", f"/dashboard/api/mentions?root={quoted}&after=x").status == 400
    missing = quote((root.parent / "missing").as_posix(), safe="")
    assert daemon.http_request("GET", f"/dashboard/api/mentions?root={missing}&after=0").json() == {"posts": [], "newest": 0}
