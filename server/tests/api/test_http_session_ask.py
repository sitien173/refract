"""Session ask routes: the hook routes behind `ask_token` and the dashboard routes behind CSRF."""

from __future__ import annotations

import json
import threading
import time

import pytest

from tests.api.support import bb_ask_token, bb_browser_headers
from tests.contract import conftest as contract_conftest

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

QUESTIONS = [
    {
        "question": "Which color?",
        "header": "Color",
        "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}],
        "multiSelect": False,
    },
    {
        "question": "Which sizes?",
        "header": "Size",
        "options": [{"label": "S", "description": "s"}, {"label": "M", "description": "m"}],
        "multiSelect": True,
    },
]


_BB_ASK_PATHS = ["/session-ask", "/session-ask/x/wait", "/session-ask/close", "/session-ask/channel"]


def _bb_hook(daemon, path, payload, *, headers=None, raw=None, timeout=10.0):
    """A POST of the hook: the ask token of daemon.json in a bearer header unless headers replaces it."""
    auth = {"Authorization": f"Bearer {bb_ask_token(daemon)}", "Content-Type": "application/json"}
    return daemon.http_request(
        "POST", path, body=payload if raw is None else raw, headers=auth if headers is None else headers, timeout=timeout,
    )


def _bb_create_question(daemon, session_id="s1"):
    response = _bb_hook(daemon, "/session-ask", {
        "kind": "question", "session_id": session_id, "cwd": "/work/proj", "questions": QUESTIONS,
    })
    assert response.status == 200, response.body
    return response.json()["id"]


def _bb_answer(daemon, ask_id, payload):
    return daemon.http_request(
        "POST", f"/dashboard/api/session-questions/{ask_id}/answer", body=payload, headers=bb_browser_headers(daemon),
    )


def test_daemon_ask_token_is_fresh_hex_that_cannot_shut_the_daemon_down(daemon):
    token = bb_ask_token(daemon)
    data = json.loads((daemon.home / "daemon.json").read_text(encoding="utf-8"))
    assert len(token) == 64 and int(token, 16) >= 0 and token != data["token"]
    rejected = daemon.http_request(
        "POST", "/dashboard/api/shutdown", headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    assert (rejected.status, rejected.json()["code"]) == (401, "unauthorized")


def test_daemon_create_question_and_reply_list_on_the_dashboard_and_report_deadlines(daemon):
    ask_id = _bb_create_question(daemon)
    reply = _bb_hook(daemon, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "Go on?"})
    assert reply.status == 200 and reply.json()["deadline_s"] == 3540
    listing = daemon.http_request("GET", "/dashboard/api/session-questions")
    assert listing.status == 200 and listing.headers["cache-control"] == "no-store"
    question, asked = listing.json()["items"]
    assert set(question) == {"id", "kind", "session_id", "cwd", "questions", "message", "created_at", "deadline_at"}
    assert (question["id"], question["kind"], question["session_id"], question["cwd"]) == (ask_id, "question", "s1", "/work/proj")
    assert question["questions"] == QUESTIONS and question["message"] == ""
    assert question["created_at"].endswith("+00:00") and question["created_at"] < question["deadline_at"]
    assert (asked["kind"], asked["message"], asked["questions"]) == ("reply", "Go on?", [])
    permission = _bb_hook(daemon, "/session-ask", {
        "kind": "permission", "session_id": "s2", "cwd": "/w", "request_id": "r1", "tool_name": "Bash",
        "description": "run ls", "input_preview": "ls -la",
    })
    assert permission.status == 200
    items = daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"]
    shown = items[-1]
    assert (shown["kind"], shown["request_id"], shown["tool_name"], shown["input_preview"]) == ("permission", "r1", "Bash", "ls -la")


@pytest.mark.parametrize("path", _BB_ASK_PATHS)
def test_daemon_hook_routes_reject_a_missing_or_wrong_token_with_401(daemon, path):
    body = {"kind": "reply", "session_id": "s", "cwd": "/", "message": "m"}
    token = bb_ask_token(daemon)
    for headers in (
        {"Content-Type": "application/json"},
        {"Authorization": "Bearer wrong", "Content-Type": "application/json"},
        {"Authorization": f"Basic {token}", "Content-Type": "application/json"},
        {"Authorization": "Bearer ", "Content-Type": "application/json"},
    ):
        response = _bb_hook(daemon, path, body, headers=headers)
        assert (response.status, response.json()["code"]) == (401, "unauthorized"), headers
    assert daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"] == []


def test_daemon_create_and_close_reject_invalid_bodies_with_400(daemon):
    for payload in (
        [], {}, {"kind": "other", "session_id": "s", "cwd": "/"},
        {"kind": "question", "session_id": "", "cwd": "/", "questions": QUESTIONS},
        {"kind": "question", "session_id": "s", "cwd": 3, "questions": QUESTIONS},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": []},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": [QUESTIONS[0], QUESTIONS[0]]},
        {"kind": "reply", "session_id": "s", "cwd": "/", "message": ""},
        {"kind": "reply", "session_id": "s", "cwd": "/"},
    ):
        response = _bb_hook(daemon, "/session-ask", payload)
        assert (response.status, response.json()["code"]) == (400, "invalid_request"), payload
    assert _bb_hook(daemon, "/session-ask", None, raw=b"{not json").status == 400
    huge = json.dumps({"kind": "reply", "session_id": "s", "cwd": "/", "message": "x" * (256 * 1024 + 1)})
    assert _bb_hook(daemon, "/session-ask", None, raw=huge.encode()).status == 400
    for prompt_id in ("", 7, None, ["p"]):
        created = _bb_hook(daemon, "/session-ask", {
            "kind": "reply", "session_id": "s", "cwd": "/", "message": "m", "prompt_id": prompt_id,
        })
        closed = _bb_hook(daemon, "/session-ask/close", {"session_id": "s", "prompt_id": prompt_id})
        assert (created.status, closed.status) == (400, 400), prompt_id
    for payload in ({}, {"session_id": ""}, {"session_id": 4}, []):
        response = _bb_hook(daemon, "/session-ask/close", payload)
        assert (response.status, response.json()["code"]) == (400, "invalid_request"), payload
    assert daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"] == []


def test_daemon_reply_created_after_a_close_with_another_prompt_id_is_closed_at_once(daemon):
    assert _bb_hook(daemon, "/session-ask/close", {"session_id": "s1", "prompt_id": "p2"}).json() == {"closed": 0}
    late = _bb_hook(daemon, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "late", "prompt_id": "p1"})
    assert late.status == 200
    waited = _bb_hook(daemon, f"/session-ask/{late.json()['id']}/wait", {})
    assert waited.json()["state"] == "closed"
    assert daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"] == []
    same = _bb_hook(daemon, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "now", "prompt_id": "p2"})
    items = daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"]
    assert [item["id"] for item in items] == [same.json()["id"]]
    unknown = _bb_hook(daemon, "/session-ask/nope/wait", {})
    assert (unknown.status, unknown.json()["code"]) == (404, "unknown_ask")


def test_daemon_wait_returns_the_answers_after_a_dashboard_answer_and_the_ask_then_closes(daemon):
    ask_id = _bb_create_question(daemon)
    results = []
    waiter = threading.Thread(target=lambda: results.append(_bb_hook(daemon, f"/session-ask/{ask_id}/wait", {}, timeout=30)))
    waiter.start()
    try:
        time.sleep(0.3)
        answered = _bb_answer(daemon, ask_id, {"answers": {
            "Which color?": {"labels": ["Red"], "other": ""}, "Which sizes?": {"labels": ["S", "M"], "other": "XXL"},
        }})
        assert (answered.status, answered.json()) == (200, {"state": "answered"})
    finally:
        waiter.join(30)
    assert results[0].status == 200
    assert results[0].json() == {
        "state": "answered", "answers": {"Which color?": "Red", "Which sizes?": "S, M, XXL"}, "reply": "", "source": "dashboard",
    }
    again = _bb_answer(daemon, ask_id, {"answers": {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}})
    assert (again.status, again.json()["code"]) == (409, "ask_closed")

    created = _bb_hook(daemon, "/session-ask", {"kind": "reply", "session_id": "s2", "cwd": "/w", "message": "Go on?"}).json()
    assert _bb_answer(daemon, created["id"], {"reply": "yes"}).json() == {"state": "answered"}
    assert _bb_hook(daemon, f"/session-ask/{created['id']}/wait", {}).json() == {
        "state": "answered", "answers": {}, "reply": "yes", "source": "dashboard",
    }


def test_daemon_wait_returns_closed_when_the_session_closes(daemon):
    ask_id = _bb_create_question(daemon)
    results = []
    waiter = threading.Thread(target=lambda: results.append(_bb_hook(daemon, f"/session-ask/{ask_id}/wait", {}, timeout=30)))
    waiter.start()
    try:
        time.sleep(0.3)
        closed = _bb_hook(daemon, "/session-ask/close", {"session_id": "s1"})
        assert (closed.status, closed.json()) == (200, {"closed": 1})
    finally:
        waiter.join(30)
    assert results[0].json()["state"] == "closed"
    assert _bb_hook(daemon, "/session-ask/close", {"session_id": "s1"}).json() == {"closed": 0}
    closed_answer = _bb_answer(daemon, ask_id, {"answers": {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}})
    assert (closed_answer.status, closed_answer.json()["code"]) == (409, "ask_closed")


def test_daemon_answer_rejects_invalid_answers_and_unknown_asks_and_missing_dashboard_headers(daemon):
    cases = [
        {"Which color?": {"labels": ["Green"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red", "Blue"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": [], "other": "  "}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": ""}, "Which sizes?": {"labels": ["S"]}, "Extra?": {"labels": ["x"]}},
        {"Which color?": "Red", "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": [3], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": 5}, "Which sizes?": {"labels": ["S"], "other": ""}},
    ]
    ask_id = _bb_create_question(daemon)
    for answers in cases:
        rejected = _bb_answer(daemon, ask_id, {"answers": answers})
        assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), answers
    assert _bb_answer(daemon, ask_id, {"reply": "x"}).status == 400
    assert daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"][0]["id"] == ask_id
    missing = _bb_answer(daemon, "nope", {"reply": "x"})
    assert (missing.status, missing.json()["code"]) == (404, "unknown_ask")

    path = f"/dashboard/api/session-questions/{ask_id}/answer"
    body = {"answers": {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}}
    browser = bb_browser_headers(daemon)
    assert daemon.http_request("POST", path, body=body, headers={**browser, "X-Refract-Dashboard": "0"}).status == 403
    assert daemon.http_request("POST", path, body=body, headers={**browser, "Origin": "http://evil.example"}).status == 403
    assert daemon.http_request("POST", path, body=body, headers={"Content-Type": "application/json"}).status == 403
    assert daemon.http_request("GET", "/dashboard/api/session-questions", headers={"Origin": "http://evil.example"}).status == 403
    assert daemon.http_request("GET", "/dashboard/api/session-questions").json()["items"][0]["id"] == ask_id
    alone = _bb_answer(daemon, ask_id, {"answers": {"Which color?": {"labels": [], "other": "Green"}, "Which sizes?": {"labels": ["M"]}}})
    assert alone.status == 200


def test_daemon_json_holds_a_new_ask_token_after_each_start(daemon):
    first = bb_ask_token(daemon)
    daemon.restart()
    second = bb_ask_token(daemon)
    assert len(second) == 64 and second != first
    stale = _bb_hook(daemon, "/session-ask/close", {"session_id": "s"}, headers={
        "Authorization": f"Bearer {first}", "Content-Type": "application/json",
    })
    assert (stale.status, stale.json()["code"]) == (401, "unauthorized")
