"""Remote dashboard access: the access rule, login sessions, and the remote-mode Origin rule."""

from __future__ import annotations

import hmac
import json
import logging
import re
from http.cookies import SimpleCookie
from typing import Any

import pytest
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.testclient import TestClient

from refract.api.http.auth import auth_routes
from refract.api.http.common import (
    SESSION_COOKIE,
    SESSION_MAX_AGE_S,
    DashboardState,
    SessionStore,
    check_csrf,
    dashboard_route,
    loopback_route,
)
from refract.api.http.routes import register_dashboard_routes
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import (
    ContractDaemon,
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

TOKEN = "a1" * 32
REMOTE_CLIENT = ("203.0.113.5", 4000)
LOOPBACK_CLIENT = ("127.0.0.1", 4000)
BASE = "http://203.0.113.9:8765"
LOOPBACK_BASE = "http://127.0.0.1:8765"


def _state(*, remote: bool, runtime: Any = None) -> DashboardState:
    return DashboardState(runtime=runtime, remote_access=remote, login_token=TOKEN if remote else "")


def _attach(routes: list[Any], state: DashboardState | None) -> Starlette:
    app = Starlette(routes=routes)
    if state is not None:
        app.state.refract_dashboard = state
    return app


def _client(app: Starlette, *, base: str, peer: tuple[str, int]) -> TestClient:
    return TestClient(app, base_url=base, client=peer)


def _cookie(session_id: str) -> dict[str, str]:
    return {"Cookie": f"{SESSION_COOKIE}={session_id}"}


def _post_headers(origin: str = BASE, **extra: str) -> dict[str, str]:
    return {"Origin": origin, "X-Refract-Dashboard": "1", "Content-Type": "application/json", **extra}


async def _probe(request: Request) -> Response:
    return JSONResponse({"ok": True})


async def _csrf_probe(request: Request) -> Response:
    rejected = check_csrf(request)
    return rejected if rejected is not None else JSONResponse({"ok": True})


def _probe_app(state: DashboardState | None, *, public: bool = False) -> Starlette:
    return _attach(
        [
            dashboard_route("/dashboard/probe", _probe, ["GET"], session_required=not public),
            dashboard_route("/dashboard/csrf", _csrf_probe, ["POST"], session_required=False),
            loopback_route("/ask", _probe, ["GET"]),
        ],
        state,
    )


# Access rule table: dashboard rows.


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
@pytest.mark.parametrize("public", [False, True], ids=["gated", "public"])
@pytest.mark.python_only
def test_loopback_client_with_loopback_host_is_allowed_without_a_session(remote: bool, public: bool) -> None:
    app = _probe_app(_state(remote=remote), public=public)
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        assert client.get("/dashboard/probe").status_code == 200


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
@pytest.mark.parametrize("public", [False, True], ids=["gated", "public"])
@pytest.mark.python_only
def test_loopback_client_with_foreign_host_gets_403_in_every_mode(remote: bool, public: bool) -> None:
    app = _probe_app(_state(remote=remote), public=public)
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        response = client.get("/dashboard/probe", headers={"Host": "evil.example:8765"})
    assert response.status_code == 403
    assert response.json()["code"] == "forbidden"


@pytest.mark.parametrize("public", [False, True], ids=["gated", "public"])
@pytest.mark.python_only
def test_non_loopback_client_gets_403_when_remote_access_is_off(public: bool) -> None:
    app = _probe_app(_state(remote=False), public=public)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.get("/dashboard/probe").status_code == 403


@pytest.mark.python_only
def test_non_loopback_client_reaches_a_public_route_in_remote_mode_without_a_session() -> None:
    app = _probe_app(_state(remote=True), public=True)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.get("/dashboard/probe").status_code == 200


@pytest.mark.python_only
def test_non_loopback_client_without_a_session_gets_401_login_required() -> None:
    app = _probe_app(_state(remote=True))
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.get("/dashboard/probe")
    assert response.status_code == 401
    assert response.json()["code"] == "login_required"


@pytest.mark.python_only
def test_non_loopback_client_with_a_valid_session_reaches_a_gated_route() -> None:
    state = _state(remote=True)
    session_id = state.sessions.create()
    with _client(_probe_app(state), base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.get("/dashboard/probe", headers=_cookie(session_id)).status_code == 200


@pytest.mark.python_only
def test_non_loopback_client_with_an_unknown_session_gets_401_login_required() -> None:
    state = _state(remote=True)
    state.sessions.create()
    with _client(_probe_app(state), base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.get("/dashboard/probe", headers=_cookie("not-a-session"))
    assert response.status_code == 401
    assert response.json()["code"] == "login_required"


@pytest.mark.python_only
def test_non_loopback_client_with_an_expired_session_gets_401_login_required() -> None:
    state = _state(remote=True)
    now = [1000.0]
    state.sessions.clock = lambda: now[0]
    session_id = state.sessions.create()
    now[0] += SESSION_MAX_AGE_S + 1
    with _client(_probe_app(state), base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.get("/dashboard/probe", headers=_cookie(session_id))
    assert response.status_code == 401
    assert response.json()["code"] == "login_required"


@pytest.mark.python_only
def test_a_session_is_valid_until_seven_days_pass() -> None:
    sessions = SessionStore()
    now = [50.0]
    sessions.clock = lambda: now[0]
    session_id = sessions.create()
    assert SESSION_MAX_AGE_S == 7 * 24 * 60 * 60
    now[0] += SESSION_MAX_AGE_S - 1
    assert sessions.valid(session_id)
    now[0] += 1
    assert not sessions.valid(session_id)


@pytest.mark.python_only
def test_session_ids_are_unique_url_safe_and_long() -> None:
    sessions = SessionStore()
    first, second = sessions.create(), sessions.create()
    assert first != second
    assert len(first) >= 43
    assert all(ch.isalnum() or ch in "-_" for ch in first)


@pytest.mark.python_only
def test_revoked_and_missing_session_ids_are_not_valid() -> None:
    sessions = SessionStore()
    session_id = sessions.create()
    sessions.revoke(session_id)
    assert not sessions.valid(session_id)
    assert not sessions.valid(None)
    assert not sessions.valid("")
    sessions.revoke(None)


@pytest.mark.python_only
def test_session_ids_are_compared_with_hmac_compare_digest(monkeypatch: pytest.MonkeyPatch) -> None:
    sessions = SessionStore()
    session_id = sessions.create()
    calls: list[tuple[Any, Any]] = []
    real = hmac.compare_digest

    def tracking(left: Any, right: Any) -> bool:
        calls.append((left, right))
        return real(left, right)

    monkeypatch.setattr(hmac, "compare_digest", tracking)
    assert sessions.valid(session_id)
    assert not sessions.valid("wrong")
    assert len(calls) >= 2


@pytest.mark.python_only
def test_non_loopback_client_gets_403_when_the_app_has_no_dashboard_state() -> None:
    with _client(_probe_app(None), base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.get("/dashboard/probe").status_code == 403


# Access rule table: worker, hook, and shutdown rows stay loopback-only.


@pytest.mark.python_only
def test_loopback_route_stays_403_for_a_non_loopback_client_in_remote_mode_even_with_a_session() -> None:
    state = _state(remote=True)
    session_id = state.sessions.create()
    with _client(_probe_app(state), base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.get("/ask", headers=_cookie(session_id)).status_code == 403


# Remote-mode Origin rule.


@pytest.mark.parametrize(
    ("origin", "accepted"),
    [
        (BASE, True),
        ("http://evil.example", False),
        ("http://203.0.113.9:9999", False),
        ("https://203.0.113.9:8765", False),
        ("http://203.0.113.10:8765", False),
    ],
    ids=["same-origin", "foreign-host", "other-port", "other-scheme", "other-ip"],
)
@pytest.mark.python_only
def test_remote_mode_accepts_only_an_origin_equal_to_the_request_for_a_non_loopback_client(
    origin: str, accepted: bool
) -> None:
    with _client(_probe_app(_state(remote=True)), base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post("/dashboard/csrf", content=b"{}", headers=_post_headers(origin))
    if accepted:
        assert response.status_code == 200
    else:
        assert response.status_code == 403
        assert response.json()["code"] == "csrf_rejected"


@pytest.mark.python_only
def test_remote_mode_origin_rule_does_not_relax_for_a_loopback_client() -> None:
    with _client(_probe_app(_state(remote=True)), base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        response = client.post("/dashboard/csrf", content=b"{}", headers=_post_headers("http://203.0.113.9:8765"))
    assert response.status_code == 403
    assert response.json()["code"] == "csrf_rejected"


# Login, logout, and session routes.

LOGIN = "/dashboard/api/login"
LOGOUT = "/dashboard/api/logout"
SESSION = "/dashboard/api/session"


def _routes(state: DashboardState) -> list[Any]:
    """The routes that `create_application` serves: the login routes first, then the dashboard routes."""
    return [*auth_routes(state), *register_dashboard_routes(state)]


def _daemon(*, remote: bool = True) -> tuple[Starlette, DashboardState]:
    state = _state(remote=remote)
    return _attach(_routes(state), state), state


def _login(client: TestClient, token: str = TOKEN, *, origin: str = BASE) -> Any:
    response = client.post(LOGIN, json={"token": token}, headers=_post_headers(origin))
    client.cookies.clear()
    return response


def _set_cookie(response: Any) -> Any:
    jar: SimpleCookie = SimpleCookie()
    jar.load(response.headers["set-cookie"])
    return jar[SESSION_COOKIE]


@pytest.mark.python_only
def test_a_correct_login_returns_204_and_sets_the_session_cookie() -> None:
    app, state = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = _login(client)
    assert response.status_code == 204
    assert response.content == b""
    morsel = _set_cookie(response)
    assert state.sessions.valid(morsel.value)
    assert morsel["httponly"] is True
    assert morsel["samesite"].lower() == "strict"
    assert morsel["path"] == "/dashboard"
    assert morsel["max-age"] == str(SESSION_MAX_AGE_S) == "604800"
    assert not morsel["secure"]


@pytest.mark.python_only
def test_a_login_over_https_sets_a_secure_cookie() -> None:
    app, _ = _daemon()
    with _client(app, base="https://203.0.113.9", peer=REMOTE_CLIENT) as client:
        response = _login(client, origin="https://203.0.113.9")
    assert response.status_code == 204
    assert _set_cookie(response)["secure"] is True


@pytest.mark.python_only
def test_the_session_cookie_from_a_login_opens_gated_routes() -> None:
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        session_id = _set_cookie(_login(client)).value
        assert client.get("/dashboard/api/live").status_code == 401
        assert client.get("/dashboard/api/live", headers=_cookie(session_id)).status_code == 503


@pytest.mark.parametrize(
    "body",
    [{"token": "wrong"}, {"token": TOKEN[:-1]}, {"token": TOKEN + "0"}, {"token": ""}, {"token": 7}, {"token": "\u00e9"}, {}],
    ids=["wrong", "truncated", "extended", "empty", "number", "non-ascii", "missing"],
)
@pytest.mark.python_only
def test_a_wrong_token_returns_401_invalid_token_and_creates_no_session(body: dict[str, Any]) -> None:
    app, state = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post(LOGIN, json=body, headers=_post_headers())
    assert response.status_code == 401
    assert response.json()["code"] == "invalid_token"
    assert "set-cookie" not in response.headers
    assert not state.sessions._expires


@pytest.mark.python_only
def test_an_empty_login_token_setting_never_matches_an_empty_token() -> None:
    state = DashboardState(remote_access=True, login_token="")
    app = _attach(_routes(state), state)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post(LOGIN, json={"token": ""}, headers=_post_headers())
    assert response.status_code == 401
    assert response.json()["code"] == "invalid_token"


@pytest.mark.python_only
def test_a_malformed_login_body_returns_400() -> None:
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post(LOGIN, content=b"{not json", headers=_post_headers())
    assert response.status_code == 400
    assert response.json()["code"] == "invalid_request"


@pytest.mark.python_only
def test_the_login_token_is_compared_with_hmac_compare_digest(monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[tuple[Any, Any]] = []
    real = hmac.compare_digest

    def tracking(left: Any, right: Any) -> bool:
        calls.append((left, right))
        return real(left, right)

    app, _ = _daemon()
    monkeypatch.setattr(hmac, "compare_digest", tracking)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.post(LOGIN, json={"token": "wrong"}, headers=_post_headers()).status_code == 401
        assert client.post(LOGIN, json={"token": TOKEN}, headers=_post_headers()).status_code == 204
    assert (b"wrong", TOKEN.encode()) in calls
    assert (TOKEN.encode(), TOKEN.encode()) in calls


@pytest.mark.parametrize("path", [LOGIN, LOGOUT])
@pytest.mark.parametrize(
    ("headers", "status", "code"),
    [
        ({"X-Refract-Dashboard": "1", "Content-Type": "application/json"}, 403, "csrf_rejected"),
        ({"Origin": "http://evil.example", "X-Refract-Dashboard": "1", "Content-Type": "application/json"}, 403, "csrf_rejected"),
        ({"Origin": BASE, "Content-Type": "application/json"}, 403, "csrf_rejected"),
        ({"Origin": "null", "X-Refract-Dashboard": "1", "Content-Type": "application/json"}, 403, "csrf_rejected"),
        ({"Origin": BASE, "X-Refract-Dashboard": "1", "Content-Type": "text/plain"}, 415, "unsupported_media_type"),
    ],
    ids=["no-origin", "foreign-origin", "no-header", "null-origin", "not-json"],
)
@pytest.mark.python_only
def test_login_and_logout_apply_the_dashboard_csrf_rule(
    path: str, headers: dict[str, str], status: int, code: str
) -> None:
    app, state = _daemon()
    session_id = state.sessions.create()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post(path, content=json.dumps({"token": TOKEN}).encode(), headers=headers)
    assert response.status_code == status
    assert response.json()["code"] == code
    assert "set-cookie" not in response.headers
    assert state.sessions.valid(session_id)
    assert len(state.sessions._expires) == 1


@pytest.mark.python_only
def test_login_returns_404_for_a_loopback_client_when_remote_access_is_off() -> None:
    app, state = _daemon(remote=False)
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        response = client.post(LOGIN, json={"token": TOKEN}, headers=_post_headers(LOOPBACK_BASE))
    assert response.status_code == 404
    assert response.json()["code"] == "login_disabled"
    assert not state.sessions._expires


@pytest.mark.parametrize("path", [LOGIN, LOGOUT, SESSION])
@pytest.mark.python_only
def test_login_routes_are_403_for_a_non_loopback_client_when_remote_access_is_off(path: str) -> None:
    app, _ = _daemon(remote=False)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        if path == SESSION:
            response = client.get(path)
        else:
            response = client.post(path, json={"token": TOKEN}, headers=_post_headers())
    assert response.status_code == 403
    assert response.json()["code"] == "forbidden"


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
@pytest.mark.parametrize("path", [LOGIN, LOGOUT, SESSION])
@pytest.mark.python_only
def test_login_routes_are_403_for_a_loopback_client_with_a_foreign_host(path: str, remote: bool) -> None:
    app, _ = _daemon(remote=remote)
    host = {"Host": "evil.example:8765"}
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        if path == SESSION:
            response = client.get(path, headers=host)
        else:
            response = client.post(path, json={"token": TOKEN}, headers={**_post_headers("http://evil.example:8765"), **host})
    assert response.status_code == 403
    assert response.json()["code"] == "forbidden"


@pytest.mark.python_only
def test_logout_ends_the_session_and_clears_the_cookie() -> None:
    app, state = _daemon()
    other = state.sessions.create()
    session_id = state.sessions.create()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.post(LOGOUT, json={}, headers=_post_headers(**_cookie(session_id)))
        assert response.status_code == 204
        morsel = _set_cookie(response)
        assert morsel.value == ""
        assert morsel["max-age"] == "0"
        assert morsel["path"] == "/dashboard"
        assert not state.sessions.valid(session_id)
        assert state.sessions.valid(other)
        again = client.get("/dashboard/api/live", headers=_cookie(session_id))
    assert again.status_code == 401
    assert again.json()["code"] == "login_required"


@pytest.mark.python_only
def test_logout_without_a_session_still_returns_204() -> None:
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        assert client.post(LOGOUT, json={}, headers=_post_headers()).status_code == 204


@pytest.mark.parametrize(
    ("remote", "peer", "base", "cookie", "expected"),
    [
        (True, REMOTE_CLIENT, BASE, False, {"login_required": True, "authenticated": False}),
        (True, REMOTE_CLIENT, BASE, True, {"login_required": True, "authenticated": True}),
        (True, LOOPBACK_CLIENT, LOOPBACK_BASE, False, {"login_required": False, "authenticated": False}),
        (False, LOOPBACK_CLIENT, LOOPBACK_BASE, False, {"login_required": False, "authenticated": False}),
    ],
    ids=["remote-no-cookie", "remote-cookie", "loopback-remote-on", "loopback-remote-off"],
)
@pytest.mark.python_only
def test_the_session_route_reports_login_state(
    remote: bool, peer: tuple[str, int], base: str, cookie: bool, expected: dict[str, bool]
) -> None:
    app, state = _daemon(remote=remote)
    headers = _cookie(state.sessions.create()) if cookie else {}
    with _client(app, base=base, peer=peer) as client:
        response = client.get(SESSION, headers=headers)
    assert response.status_code == 200
    assert response.json() == expected
    assert response.headers["cache-control"] == "no-store"


@pytest.mark.python_only
def test_the_session_route_reports_an_expired_session_as_not_authenticated() -> None:
    app, state = _daemon()
    now = [10.0]
    state.sessions.clock = lambda: now[0]
    session_id = state.sessions.create()
    now[0] += SESSION_MAX_AGE_S
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.get(SESSION, headers=_cookie(session_id))
    assert response.json() == {"login_required": True, "authenticated": False}


@pytest.mark.python_only
def test_the_session_route_rejects_a_foreign_origin() -> None:
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = client.get(SESSION, headers={"Origin": "http://evil.example"})
    assert response.status_code == 403
    assert response.json()["code"] == "csrf_rejected"


@pytest.mark.python_only
def test_no_log_line_holds_the_token_or_a_session_id(caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level(logging.DEBUG)
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        client.post(LOGIN, json={"token": "wrong-guess-value"}, headers=_post_headers())
        session_id = _set_cookie(_login(client)).value
        client.get("/dashboard/api/live", headers=_cookie(session_id))
        client.get("/dashboard/api/live", headers=_cookie("unknown-session-value"))
        client.post(LOGOUT, json={}, headers=_post_headers(**_cookie(session_id)))
    events = {getattr(record, "event", None) for record in caplog.records}
    assert {"dashboard.login_failed", "dashboard.login", "dashboard.logout"} <= events
    for secret in (TOKEN, session_id, "wrong-guess-value", "unknown-session-value"):
        assert secret not in caplog.text
        assert all(secret not in record.getMessage() for record in caplog.records)


# Access rule table over every registered dashboard, worker, and hook route.

_PUBLIC_PATHS = {
    "/dashboard",
    "/dashboard/",
    "/dashboard/{path:path}",
    "/dashboard/assets",
    "/dashboard/assets/{path:path}",
    LOGIN,
    LOGOUT,
    SESSION,
}
_NEVER_REMOTE_PATHS = {
    "/dashboard/api/shutdown",
    "/dashboard/api/workspaces/prune",
    "/ask",
    "/steps",
    "/board/prompt",
    "/board/context",
    "/board/post",
    "/board/handoff",
    "/board/pull",
    "/board/diff",
    "/session-ask",
    "/session-ask/close",
    "/session-ask/channel",
    "/session-ask/{ask_id}/wait",
}


def _route_cases() -> list[Any]:
    cases = []
    for route in _routes(DashboardState()):
        method = next(m for m in ("POST", "GET") if m in route.methods)  # type: ignore[attr-defined]
        if route.path in _NEVER_REMOTE_PATHS:  # type: ignore[attr-defined]
            group = "never-remote"
        elif route.path in _PUBLIC_PATHS:  # type: ignore[attr-defined]
            group = "public"
        else:
            group = "gated"
        concrete = re.sub(r"\{[^}]*\}", "x", route.path)  # type: ignore[attr-defined]
        cases.append(pytest.param(group, method, concrete, id=f"{method} {route.path}"))  # type: ignore[attr-defined]
    return cases


ROUTE_CASES = _route_cases()


def _call(client: TestClient, method: str, path: str, *, origin: str, **headers: str) -> Any:
    if method == "GET":
        return client.get(path, headers=headers)
    return client.post(path, content=b"{}", headers=_post_headers(origin, **headers))


@pytest.mark.python_only
def test_every_worker_hook_and_shutdown_route_is_in_the_loopback_only_list() -> None:
    paths = {route.path for route in _routes(DashboardState())}  # type: ignore[attr-defined]
    assert _NEVER_REMOTE_PATHS <= paths


@pytest.mark.parametrize(("group", "method", "path"), ROUTE_CASES)
@pytest.mark.python_only
def test_remote_off_gives_a_non_loopback_client_403_on_every_route(group: str, method: str, path: str) -> None:
    app, _ = _daemon(remote=False)
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = _call(client, method, path, origin=BASE)
    assert response.status_code == 403


@pytest.mark.parametrize(("group", "method", "path"), ROUTE_CASES)
@pytest.mark.python_only
def test_remote_on_without_a_session_reaches_only_the_public_routes(group: str, method: str, path: str) -> None:
    app, _ = _daemon()
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = _call(client, method, path, origin=BASE)
    if group == "public":
        assert response.status_code not in (401, 403) or response.json().get("code") == "invalid_token"
    elif group == "gated":
        assert response.status_code == 401
        assert response.json()["code"] == "login_required"
    else:
        assert response.status_code == 403
        assert response.json()["code"] == "forbidden"


@pytest.mark.parametrize(("group", "method", "path"), ROUTE_CASES)
@pytest.mark.python_only
def test_remote_on_with_a_session_reaches_gated_routes_but_never_worker_routes(
    group: str, method: str, path: str
) -> None:
    app, state = _daemon()
    headers = _cookie(state.sessions.create())
    with _client(app, base=BASE, peer=REMOTE_CLIENT) as client:
        response = _call(client, method, path, origin=BASE, **headers)
    if group == "never-remote":
        assert response.status_code == 403
        assert response.json()["code"] == "forbidden"
    else:
        assert response.status_code not in (401, 403) or response.json().get("code") == "invalid_token"


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
@pytest.mark.parametrize(("group", "method", "path"), ROUTE_CASES)
@pytest.mark.python_only
def test_a_loopback_client_with_a_foreign_host_gets_403_on_every_route(
    group: str, method: str, path: str, remote: bool
) -> None:
    app, state = _daemon(remote=remote)
    headers = _cookie(state.sessions.create())
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        response = _call(client, method, path, origin="http://evil.example:8765", Host="evil.example:8765", **headers)
    assert response.status_code == 403
    assert response.json()["code"] == "forbidden"


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
@pytest.mark.parametrize(("group", "method", "path"), [case for case in ROUTE_CASES if case.values[0] == "gated"])
@pytest.mark.python_only
def test_a_loopback_client_with_a_loopback_host_needs_no_session(
    group: str, method: str, path: str, remote: bool
) -> None:
    app, _ = _daemon(remote=remote)
    with _client(app, base=LOOPBACK_BASE, peer=LOOPBACK_CLIENT) as client:
        response = _call(client, method, path, origin=LOOPBACK_BASE)
    assert response.status_code not in (401, 403)


def _browser_headers(daemon: ContractDaemon) -> dict[str, str]:
    return {
        "Origin": f"http://127.0.0.1:{daemon.port}",
        "X-Refract-Dashboard": "1",
        "Content-Type": "application/json",
    }


def test_session_status_on_loopback_needs_no_login(daemon: ContractDaemon) -> None:
    response = daemon.http_request("GET", "/dashboard/api/session")

    assert response.status == 200
    assert response.json() == {"login_required": False, "authenticated": False}
    assert response.headers["cache-control"] == "no-store"


def test_login_is_disabled_without_remote_access(daemon: ContractDaemon) -> None:
    response = daemon.http_request(
        "POST", "/dashboard/api/login", body={"token": "x"}, headers=_browser_headers(daemon)
    )

    assert response.status == 404
    assert response.json()["code"] == "login_disabled"
    assert response.json()["error"] == "Login is not enabled"
    assert "set-cookie" not in response.headers


@pytest.mark.parametrize("path", ["/dashboard/api/login", "/dashboard/api/logout"])
def test_login_and_logout_need_the_csrf_headers(daemon: ContractDaemon, path: str) -> None:
    response = daemon.http_request("POST", path, body={"token": "x"})

    assert response.status == 403
    assert response.json()["code"] == "csrf_rejected"


def test_logout_clears_the_session_cookie(daemon: ContractDaemon) -> None:
    response = daemon.http_request("POST", "/dashboard/api/logout", body={}, headers=_browser_headers(daemon))

    assert response.status == 204
    cookie = response.headers["set-cookie"]
    assert cookie.startswith("refract_session=")
    for attribute in ("Max-Age=0", "Path=/dashboard", "HttpOnly", "SameSite=strict"):
        assert attribute.lower() in cookie.lower(), cookie


def test_the_dashboard_serves_pages_and_api_to_a_loopback_client_without_a_session(
    daemon: ContractDaemon,
) -> None:
    page = daemon.http_request("GET", "/dashboard")
    assert page.status == 200
    assert page.headers["content-type"].startswith("text/html")
    assert daemon.http_request("GET", "/dashboard/api/jobs").status == 200


def test_a_foreign_host_header_is_forbidden(daemon: ContractDaemon) -> None:
    for path in ("/dashboard/api/jobs", "/dashboard"):
        response = daemon.http_request("GET", path, headers={"Host": "rebind.example:80"})
        assert response.status == 403, path
