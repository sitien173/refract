"""Tests for the worker board routes and the dashboard mentions route."""

from __future__ import annotations

import asyncio
import http.client
import json
import threading
from urllib.parse import quote

import pytest

from tests.api.support import (
    bb_browser_headers,
    bb_call,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
    bb_worker_post,
    configured_daemon,
    wait_until,
)
from tests.contract import conftest as contract_conftest
from tests.harness import MAX_POST_BYTES

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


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


@pytest.mark.asyncio
async def test_daemon_worker_routes_renew_a_host_token_lease(tmp_path):
    with configured_daemon(tmp_path, ("max_jobs = 4", "max_jobs = 4\nhost_job_lease_s = 4")) as daemon:
        _root, _seeded, _job_id, token = await _bb_worker(daemon, tmp_path)
        # Each call comes within the lease, and together they pass it.
        for route in ("/board/prompt", "/board/context", "/board/prompt"):
            await asyncio.sleep(2.0)
            assert bb_worker_post(daemon, route, {"token": token}).status == 200, route
        await asyncio.sleep(6.0)
        expired = bb_worker_post(daemon, "/board/context", {"token": token})
        assert (expired.status, expired.json()["code"]) == (403, "forbidden")


def _wait_for_board_signal(stream) -> None:
    while True:
        line = stream.readline().decode("utf-8")
        assert line, "the event stream ended"
        if line.startswith("data: ") and json.loads(line.removeprefix("data: ")) == {"job_id": "", "kind": "board"}:
            return


@pytest.mark.asyncio
async def test_daemon_a_board_job_question_and_answer_become_posts_without_the_token(daemon, tmp_path):
    _root, seeded, job_id, token = await _bb_worker(daemon, tmp_path)

    def posts(kind):
        detail = daemon.http_request("GET", f"/dashboard/api/boards/{seeded['board_id']}").json()
        return [post for post in detail["posts"] if post["kind"] == kind]

    events = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=15)
    answers = []
    asking = threading.Thread(target=lambda: answers.append(daemon.http_request(
        "POST", "/ask", body={"token": token, "question": f"Is {token} the key? Again {token}."}, timeout=30,
    )))
    try:
        events.request("GET", "/dashboard/api/events")
        stream = events.getresponse()
        asking.start()
        _wait_for_board_signal(stream)
        (question,) = wait_until(lambda: posts("question"))
    finally:
        events.close()
    expected = "Is [redacted] the key? Again [redacted]."
    assert (question["author_kind"], question["author_job_id"], question["phase"]) == ("job", job_id, 1)
    assert question["body"] == expected and question["mentions"] == []
    pending = daemon.query_db("SELECT * FROM questions WHERE job_id = ?", (job_id,))[0]
    assert expected in pending.values() and not any(token in str(value) for value in pending.values())

    path = f"/dashboard/api/jobs/{job_id}/answer"
    headers = bb_browser_headers(daemon)
    stale = daemon.http_request("POST", path, body={"question_id": "0", "answer": "stale"}, headers=headers)
    assert stale.status != 200 or stale.json()["success"] is False
    assert posts("answer") == []
    accepted = daemon.http_request(
        "POST", path, body={"question_id": str(pending["id"]), "answer": "one.py"}, headers=headers,
    )
    assert accepted.status == 200, accepted.body
    asking.join(30)
    assert answers[0].json() == {"answer": "one.py"}
    (answer,) = posts("answer")
    assert (answer["author_kind"], answer["author_job_id"], answer["phase"], answer["body"], answer["mentions"]) == (
        "user", None, 1, "one.py", [f"job:{job_id}"],
    )
