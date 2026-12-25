"""Session ask routes: the hook routes behind `ask_token` and the dashboard routes behind CSRF."""

from __future__ import annotations

import asyncio
import json
import threading
import time
from types import SimpleNamespace
from typing import Any

import pytest
from starlette.applications import Starlette

from refract.api.http import session_ask as session_ask_module
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.scheduling.hub import Hub
from refract.scheduling.session_asks import SessionAskRegistry
from tests.contract import conftest as contract_conftest
from tests.test_dashboard_api import api_request, bb_ask_token, bb_browser_headers, valid_headers
from tests.test_shutdown import _application

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

TOKEN = "ask-token-value"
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


def _setup() -> tuple[Starlette, SessionAskRegistry]:
    registry = SessionAskRegistry(Hub(), timeout_s=600)
    state = DashboardState(runtime=SimpleNamespace(session_asks=registry), ask_token=TOKEN)
    return Starlette(routes=register_dashboard_routes(state)), registry


def _bearer(token: str = TOKEN) -> tuple[tuple[str, str], ...]:
    return (("Authorization", f"Bearer {token}"), ("Content-Type", "application/json"))


async def _hook(app: Starlette, path: str, payload: Any, headers: tuple[tuple[str, str], ...] | None = None):
    return await api_request(app, path, headers=_bearer() if headers is None else headers, body=json.dumps(payload).encode())


async def _dashboard_post(app: Starlette, path: str, payload: Any, **header_kwargs: Any):
    return await api_request(app, path, headers=valid_headers(**header_kwargs), body=json.dumps(payload).encode())


async def _create_question(app: Starlette) -> str:
    status, body, _ = await _hook(
        app, "/session-ask", {"kind": "question", "session_id": "s1", "cwd": "/work/proj", "questions": QUESTIONS}
    )
    assert status == 200
    return body["id"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_create_question_returns_id_and_deadline_and_lists_it_on_the_dashboard() -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)

    status, body, headers = await api_request(app, "/dashboard/api/session-questions", method="GET")

    assert status == 200 and headers["cache-control"] == "no-store"
    (item,) = body["items"]
    assert set(item) == {"id", "kind", "session_id", "cwd", "questions", "message", "created_at", "deadline_at"}
    assert (item["id"], item["kind"], item["session_id"], item["cwd"]) == (ask_id, "question", "s1", "/work/proj")
    assert item["questions"] == QUESTIONS and item["message"] == ""
    assert item["created_at"].endswith("+00:00") and item["deadline_at"].endswith("+00:00")
    assert item["created_at"] < item["deadline_at"]
    assert registry.get(ask_id) is not None


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_create_reply_reports_the_reply_deadline() -> None:
    app, _ = _setup()
    status, body, _ = await _hook(app, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "Go on?"})
    assert status == 200 and body["deadline_s"] == 3540
    _, listing, _ = await api_request(app, "/dashboard/api/session-questions", method="GET")
    assert listing["items"][0]["kind"] == "reply" and listing["items"][0]["message"] == "Go on?"
    assert listing["items"][0]["questions"] == []


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_create_reply_rounds_the_deadline_on_an_inexact_clock() -> None:
    # (12844.0061 + 3540.0) - 12844.0061 == 3539.999999999998 in binary floating point.
    registry = SessionAskRegistry(Hub(), timeout_s=600, clock=lambda: 12844.0061)
    state = DashboardState(runtime=SimpleNamespace(session_asks=registry), ask_token=TOKEN)
    app = Starlette(routes=register_dashboard_routes(state))
    status, body, _ = await _hook(app, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "Go on?"})
    assert status == 200 and body["deadline_s"] == 3540


@pytest.mark.asyncio
@pytest.mark.parametrize("path", ["/session-ask", "/session-ask/x/wait", "/session-ask/close"])
@pytest.mark.parametrize(
    "headers",
    [
        (("Content-Type", "application/json"),),
        (("Authorization", "Bearer wrong"), ("Content-Type", "application/json")),
        (("Authorization", f"Basic {TOKEN}"), ("Content-Type", "application/json")),
        (("Authorization", "Bearer "), ("Content-Type", "application/json")),
    ],
    ids=["missing", "wrong", "wrong-scheme", "empty"],
)
@pytest.mark.python_only
async def test_hook_routes_reject_a_missing_or_wrong_token_with_401(path: str, headers) -> None:
    app, registry = _setup()
    status, body, _ = await _hook(app, path, {"kind": "reply", "session_id": "s", "cwd": "/", "message": "m"}, headers)
    assert status == 401 and body["code"] == "unauthorized"
    assert registry.open_asks() == []


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_hook_routes_reject_every_token_when_the_daemon_has_none() -> None:
    registry = SessionAskRegistry(Hub(), timeout_s=600)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(session_asks=registry))))
    status, _, _ = await _hook(app, "/session-ask/close", {"session_id": "s"}, (("Authorization", "Bearer "),))
    assert status == 401


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "payload",
    [
        [],
        {},
        {"kind": "other", "session_id": "s", "cwd": "/"},
        {"kind": "question", "session_id": "", "cwd": "/", "questions": QUESTIONS},
        {"kind": "question", "session_id": "s", "cwd": 3, "questions": QUESTIONS},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": []},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": "x"},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": [{"question": "", "options": []}]},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": [{"question": "Q", "options": "x"}]},
        {"kind": "question", "session_id": "s", "cwd": "/", "questions": [QUESTIONS[0], QUESTIONS[0]]},
        {"kind": "reply", "session_id": "s", "cwd": "/", "message": ""},
        {"kind": "reply", "session_id": "s", "cwd": "/"},
    ],
)
@pytest.mark.python_only
async def test_create_rejects_an_invalid_body_with_400(payload) -> None:
    app, registry = _setup()
    status, body, _ = await _hook(app, "/session-ask", payload)
    assert status == 400 and body["code"] == "invalid_request"
    assert registry.open_asks() == []


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_create_rejects_malformed_json_and_an_oversized_body_with_400() -> None:
    app, registry = _setup()
    status, _, _ = await api_request(app, "/session-ask", headers=_bearer(), body=b"{not json")
    assert status == 400
    huge = json.dumps({"kind": "reply", "session_id": "s", "cwd": "/", "message": "x" * (session_ask_module.MAX_BODY_BYTES + 1)})
    status, _, _ = await api_request(app, "/session-ask", headers=_bearer(), body=huge.encode())
    assert status == 400
    assert registry.open_asks() == []


@pytest.mark.asyncio
@pytest.mark.parametrize("prompt_id", ["", 7, None, ["p"]])
@pytest.mark.python_only
async def test_prompt_id_must_be_a_non_empty_string_when_present(prompt_id) -> None:
    app, registry = _setup()
    status, body, _ = await _hook(
        app, "/session-ask", {"kind": "reply", "session_id": "s", "cwd": "/", "message": "m", "prompt_id": prompt_id}
    )
    assert status == 400 and body["code"] == "invalid_request"
    status, body, _ = await _hook(app, "/session-ask/close", {"session_id": "s", "prompt_id": prompt_id})
    assert status == 400 and body["code"] == "invalid_request"
    assert registry.open_asks() == []


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_reply_created_after_a_close_with_a_different_prompt_id_is_closed_at_once() -> None:
    app, registry = _setup()
    assert (await _hook(app, "/session-ask/close", {"session_id": "s1", "prompt_id": "p2"}))[1] == {"closed": 0}
    status, created, _ = await _hook(
        app, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "late", "prompt_id": "p1"}
    )
    assert status == 200
    _, result, _ = await _hook(app, f"/session-ask/{created['id']}/wait", {})
    assert result["state"] == "closed"
    _, listing, _ = await api_request(app, "/dashboard/api/session-questions", method="GET")
    assert listing["items"] == []

    _, same, _ = await _hook(
        app, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "now", "prompt_id": "p2"}
    )
    assert registry.get(same["id"]).state == "open"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_returns_the_answers_after_a_dashboard_answer() -> None:
    app, _ = _setup()
    ask_id = await _create_question(app)
    waiter = asyncio.create_task(_hook(app, f"/session-ask/{ask_id}/wait", {}))
    await asyncio.sleep(0.02)
    assert not waiter.done()

    status, body, _ = await _dashboard_post(
        app,
        f"/dashboard/api/session-questions/{ask_id}/answer",
        {"answers": {"Which color?": {"labels": ["Red"], "other": ""}, "Which sizes?": {"labels": ["S", "M"], "other": "XXL"}}},
    )
    assert (status, body) == (200, {"state": "answered"})

    status, result, _ = await asyncio.wait_for(waiter, 2)
    assert status == 200
    assert result == {
        "state": "answered",
        "answers": {"Which color?": "Red", "Which sizes?": "S, M, XXL"},
        "reply": "",
        "source": "dashboard",
    }


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_returns_the_open_state_after_25_seconds(monkeypatch) -> None:
    assert session_ask_module.WAIT_S == 25
    monkeypatch.setattr(session_ask_module, "WAIT_S", 0.05)
    app, _ = _setup()
    ask_id = await _create_question(app)
    status, result, _ = await _hook(app, f"/session-ask/{ask_id}/wait", {})
    assert status == 200
    assert result == {"state": "open", "answers": {}, "reply": "", "source": None}


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_returns_closed_when_the_session_closes() -> None:
    app, _ = _setup()
    ask_id = await _create_question(app)
    waiter = asyncio.create_task(_hook(app, f"/session-ask/{ask_id}/wait", {}))
    await asyncio.sleep(0.02)
    status, body, _ = await _hook(app, "/session-ask/close", {"session_id": "s1"})
    assert (status, body) == (200, {"closed": 1})
    _, result, _ = await asyncio.wait_for(waiter, 2)
    assert result["state"] == "closed"
    _, again, _ = await _hook(app, "/session-ask/close", {"session_id": "s1"})
    assert again == {"closed": 0}


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_for_an_unknown_ask_is_404() -> None:
    app, _ = _setup()
    status, body, _ = await _hook(app, "/session-ask/nope/wait", {})
    assert status == 404 and body["code"] == "unknown_ask"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_cancelled_by_a_client_disconnect_leaves_no_waiter() -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)
    waiter = asyncio.create_task(_hook(app, f"/session-ask/{ask_id}/wait", {}))
    await asyncio.sleep(0.02)
    assert registry._waiters
    waiter.cancel()
    await asyncio.gather(waiter, return_exceptions=True)
    assert registry._waiters == {}


@pytest.mark.asyncio
@pytest.mark.parametrize("payload", [{}, {"session_id": ""}, {"session_id": 4}, []])
@pytest.mark.python_only
async def test_close_rejects_an_invalid_body_with_400(payload) -> None:
    app, _ = _setup()
    status, body, _ = await _hook(app, "/session-ask/close", payload)
    assert status == 400 and body["code"] == "invalid_request"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_dashboard_reply_wakes_the_wait_with_the_reply_text() -> None:
    app, _ = _setup()
    _, created, _ = await _hook(app, "/session-ask", {"kind": "reply", "session_id": "s1", "cwd": "/w", "message": "Go on?"})
    status, body, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{created['id']}/answer", {"reply": "yes"})
    assert (status, body) == (200, {"state": "answered"})
    _, result, _ = await _hook(app, f"/session-ask/{created['id']}/wait", {})
    assert result == {"state": "answered", "answers": {}, "reply": "yes", "source": "dashboard"}


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "answers",
    [
        {"Which color?": {"labels": ["Green"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red", "Blue"], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": [], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": [], "other": "  "}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": ""}, "Which sizes?": {"labels": ["S"]}, "Extra?": {"labels": ["x"]}},
        {"Which color?": "Red", "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": [3], "other": ""}, "Which sizes?": {"labels": ["S"], "other": ""}},
        {"Which color?": {"labels": ["Red"], "other": 5}, "Which sizes?": {"labels": ["S"], "other": ""}},
    ],
    ids=["unknown-label", "two-labels-single", "no-input", "blank-other", "missing-question", "extra-question", "not-object", "label-type", "other-type"],
)
@pytest.mark.python_only
async def test_answer_rejects_invalid_answers_with_400_and_stays_open(answers) -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)
    status, body, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{ask_id}/answer", {"answers": answers})
    assert status == 400 and body["code"] == "invalid_request"
    assert registry.get(ask_id).state == "open"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_answer_accepts_other_text_alone_for_a_single_choice_question() -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)
    status, _, _ = await _dashboard_post(
        app,
        f"/dashboard/api/session-questions/{ask_id}/answer",
        {"answers": {"Which color?": {"labels": [], "other": "Green"}, "Which sizes?": {"labels": ["M"]}}},
    )
    assert status == 200
    assert registry.get(ask_id).answers == {"Which color?": "Green", "Which sizes?": "M"}


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_answer_with_the_wrong_shape_for_the_ask_kind_is_400() -> None:
    app, _ = _setup()
    ask_id = await _create_question(app)
    status, _, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{ask_id}/answer", {"reply": "x"})
    assert status == 400
    _, reply, _ = await _hook(app, "/session-ask", {"kind": "reply", "session_id": "s2", "cwd": "/", "message": "m"})
    status, _, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{reply['id']}/answer", {"reply": " "})
    assert status == 400
    status, _, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{reply['id']}/answer", {"answers": {}})
    assert status == 400


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_answer_for_an_unknown_ask_is_404() -> None:
    app, _ = _setup()
    status, body, _ = await _dashboard_post(app, "/dashboard/api/session-questions/nope/answer", {"reply": "x"})
    assert status == 404 and body["code"] == "unknown_ask"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_answer_for_a_closed_or_answered_ask_is_409() -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)
    registry.close_session("s1")
    answers = {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}
    status, body, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{ask_id}/answer", {"answers": answers})
    assert status == 409 and body["code"] == "ask_closed"

    second = await _create_question(app)
    assert (await _dashboard_post(app, f"/dashboard/api/session-questions/{second}/answer", {"answers": answers}))[0] == 200
    status, _, _ = await _dashboard_post(app, f"/dashboard/api/session-questions/{second}/answer", {"answers": answers})
    assert status == 409


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_dashboard_post_without_the_dashboard_header_or_with_a_foreign_origin_is_403() -> None:
    app, registry = _setup()
    ask_id = await _create_question(app)
    path = f"/dashboard/api/session-questions/{ask_id}/answer"
    body = {"answers": {"Which color?": {"labels": ["Red"]}, "Which sizes?": {"labels": ["S"]}}}

    assert (await _dashboard_post(app, path, body, token_header="0"))[0] == 403
    assert (await _dashboard_post(app, path, body, origin="http://evil.example"))[0] == 403
    assert (await api_request(app, path, headers=(("Content-Type", "application/json"),), body=json.dumps(body).encode()))[0] == 403
    assert registry.get(ask_id).state == "open"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_dashboard_list_rejects_a_foreign_origin_and_a_non_loopback_client() -> None:
    app, _ = _setup()
    status, _, _ = await api_request(app, "/dashboard/api/session-questions", method="GET", headers=(("Origin", "http://evil.example"),))
    assert status == 403
    status, _, _ = await api_request(app, "/dashboard/api/session-questions", method="GET", client_host="10.0.0.5")
    assert status == 403


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_routes_answer_503_when_the_runtime_is_not_active() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState(ask_token=TOKEN)))
    assert (await _hook(app, "/session-ask/close", {"session_id": "s"}))[0] == 503
    assert (await api_request(app, "/dashboard/api/session-questions", method="GET"))[0] == 503


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_daemon_json_holds_a_fresh_ask_token_that_cannot_shut_the_daemon_down(tmp_path) -> None:
    tokens = []
    for _ in range(2):
        application, home = _application(tmp_path)
        async with application.router.lifespan_context(application):
            data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
            assert len(data["ask_token"]) == 64 and int(data["ask_token"], 16) >= 0
            assert data["ask_token"] != data["token"]
            state = application.state.refract_dashboard
            assert state.ask_token == data["ask_token"]
            status, body, _ = await api_request(
                application,
                "/dashboard/api/shutdown",
                headers=(("Authorization", f"Bearer {data['ask_token']}"), ("Content-Type", "application/json")),
            )
            assert status == 401 and body["code"] == "unauthorized"
            tokens.append(data["ask_token"])
    assert state.ask_token == ""
    assert tokens[0] != tokens[1]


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
