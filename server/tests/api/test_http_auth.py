"""Dashboard access on a real daemon: the loopback and Host guards, login sessions, and the Origin rule.

The cases of a client that is not loopback are Rust tests. A test cannot reach the daemon from such a client.
"""

from __future__ import annotations

import http.client
import json
from collections.abc import Iterator
from http.cookies import SimpleCookie

import pytest

from tests.api.support import bb_browser_headers, configured_daemon
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import ContractDaemon

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.workerless_daemon

LOGIN = "/dashboard/api/login"
LOGOUT = "/dashboard/api/logout"
SESSION = "/dashboard/api/session"
SESSION_COOKIE = "refract_session"

_REMOTE = ("max_jobs = 4", "max_jobs = 4\nremote_access = true")
_DEBUG = ('level = "WARNING"', 'level = "DEBUG"')

# The pages and the login routes, which need no session.
_PUBLIC_ROUTES = [
    ("GET", "/dashboard"),
    ("GET", "/dashboard/"),
    ("GET", "/dashboard/x"),
    ("GET", "/dashboard/assets"),
    ("GET", "/dashboard/assets/"),
    ("GET", "/dashboard/assets/x"),
    ("POST", LOGIN),
    ("POST", LOGOUT),
    ("GET", SESSION),
]
# The routes that a client that is not loopback reaches with a session.
_GATED_ROUTES = [
    ("GET", "/dashboard/api/live"),
    ("GET", "/dashboard/api/overview"),
    ("GET", "/dashboard/api/quotas"),
    ("GET", "/dashboard/api/stats"),
    ("GET", "/dashboard/api/jobs"),
    ("POST", "/dashboard/api/jobs"),
    ("GET", "/dashboard/api/jobs/x"),
    ("GET", "/dashboard/api/jobs/x/output"),
    ("POST", "/dashboard/api/jobs/x/cancel"),
    ("POST", "/dashboard/api/jobs/x/dismiss"),
    ("POST", "/dashboard/api/jobs/x/answer"),
    ("POST", "/dashboard/api/progress/close"),
    ("GET", "/dashboard/api/targets"),
    ("GET", "/dashboard/api/update"),
    ("GET", "/dashboard/api/events"),
    ("GET", "/dashboard/api/boards"),
    ("GET", "/dashboard/api/boards/x"),
    ("GET", "/dashboard/api/boards/x/diff"),
    ("GET", "/dashboard/api/boards/x/phases/x/journal"),
    ("GET", "/dashboard/api/mentions"),
    ("GET", "/dashboard/api/session-questions"),
    ("POST", "/dashboard/api/session-questions/x/answer"),
]
# The worker, hook, and daemon routes, which only a loopback client reaches.
_NEVER_REMOTE_ROUTES = [
    ("POST", path)
    for path in (
        "/dashboard/api/shutdown",
        "/ask",
        "/steps",
        "/board/prompt",
        "/board/context",
        "/board/post",
        "/session-ask",
        "/session-ask/close",
        "/session-ask/channel",
        "/session-ask/x/wait",
    )
]


@pytest.fixture
def remote_daemon(tmp_path) -> Iterator[ContractDaemon]:
    with configured_daemon(tmp_path, _REMOTE, _DEBUG, workers=False) as instance:
        yield instance


def _token(daemon: ContractDaemon) -> str:
    return (daemon.home / "mcp_token").read_text(encoding="utf-8").strip()


def _login(daemon: ContractDaemon, body: object = None, headers: dict[str, str] | None = None):
    payload = {"token": _token(daemon)} if body is None else body
    return daemon.http_request("POST", LOGIN, body=payload, headers=headers or bb_browser_headers(daemon))


def _set_cookie(response) -> SimpleCookie[str]:
    jar: SimpleCookie = SimpleCookie()
    jar.load(response.headers["set-cookie"])
    return jar[SESSION_COOKIE]


def _session_id(daemon: ContractDaemon) -> str:
    response = _login(daemon)
    assert response.status == 204
    return _set_cookie(response).value


def _status(daemon: ContractDaemon, method: str, path: str, headers: dict[str, str]) -> tuple[int, str]:
    """Return the status and the error code of a request, without reading a body that is a stream."""
    connection = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=30)
    try:
        connection.request(method, path, body=b"{}" if method == "POST" else None, headers=headers)
        response = connection.getresponse()
        if response.status not in (401, 403):
            return response.status, ""
        return response.status, json.loads(response.read())["code"]
    finally:
        connection.close()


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


@pytest.mark.parametrize("remote", [False, True], ids=["remote-off", "remote-on"])
def test_every_route_refuses_a_foreign_host_and_gated_routes_need_no_session_on_loopback(tmp_path, remote):
    with configured_daemon(tmp_path, *([_REMOTE] if remote else []), workers=False) as daemon:
        foreign = {**bb_browser_headers(daemon), "Origin": "http://evil.example:8765", "Host": "evil.example:8765"}
        for method, path in [*_PUBLIC_ROUTES, *_GATED_ROUTES, *_NEVER_REMOTE_ROUTES]:
            assert _status(daemon, method, path, foreign) == (403, "forbidden"), (method, path)
        for method, path in _GATED_ROUTES:
            status, _code = _status(daemon, method, path, bb_browser_headers(daemon))
            assert status not in (401, 403), (method, path, status)


def test_a_login_sets_a_new_session_cookie_and_the_session_route_reports_it(remote_daemon: ContractDaemon) -> None:
    response = _login(remote_daemon)
    assert response.status == 204 and response.body == b""
    morsel = _set_cookie(response)
    assert morsel["httponly"] is True
    assert morsel["samesite"].lower() == "strict"
    assert morsel["path"] == "/dashboard"
    assert morsel["max-age"] == "604800"
    assert not morsel["secure"]
    first, second = morsel.value, _session_id(remote_daemon)
    assert first != second and len(first) >= 43
    assert all(char.isalnum() or char in "-_" for char in first)

    # A loopback client needs no login, so the route never reports it as authenticated.
    status = remote_daemon.http_request("GET", SESSION, headers={"Cookie": f"{SESSION_COOKIE}={first}"})
    assert status.json() == {"login_required": False, "authenticated": False}
    assert status.headers["cache-control"] == "no-store"


def test_logout_with_a_session_clears_the_cookie(remote_daemon: ContractDaemon) -> None:
    session_id = _session_id(remote_daemon)
    headers = {**bb_browser_headers(remote_daemon), "Cookie": f"{SESSION_COOKIE}={session_id}"}
    response = remote_daemon.http_request("POST", LOGOUT, body={}, headers=headers)
    assert response.status == 204
    morsel = _set_cookie(response)
    assert (morsel.value, morsel["max-age"], morsel["path"]) == ("", "0", "/dashboard")


def test_a_wrong_token_returns_401_invalid_token_without_a_cookie(remote_daemon: ContractDaemon) -> None:
    token = _token(remote_daemon)
    for value in ("wrong", token[:-1], token + "0", "", 7, "é", None):
        response = _login(remote_daemon, {} if value is None else {"token": value})
        assert (response.status, response.json()["code"]) == (401, "invalid_token"), value
        assert "set-cookie" not in response.headers


def test_a_malformed_login_body_returns_400(remote_daemon: ContractDaemon) -> None:
    response = remote_daemon.http_request("POST", LOGIN, body=b"{not json", headers=bb_browser_headers(remote_daemon))
    assert (response.status, response.json()["code"]) == (400, "invalid_request")


@pytest.mark.parametrize("path", [LOGIN, LOGOUT])
def test_login_and_logout_apply_the_dashboard_csrf_rule(remote_daemon: ContractDaemon, path: str) -> None:
    origin = remote_daemon.base_url
    dashboard = {"X-Refract-Dashboard": "1", "Content-Type": "application/json"}
    cases = [
        (dashboard, 403, "csrf_rejected"),
        ({**dashboard, "Origin": "http://evil.example"}, 403, "csrf_rejected"),
        ({"Origin": origin, "Content-Type": "application/json"}, 403, "csrf_rejected"),
        ({**dashboard, "Origin": "null"}, 403, "csrf_rejected"),
        # Remote mode accepts a foreign Origin only from a client that is not loopback.
        ({**dashboard, "Origin": "http://203.0.113.9:8765"}, 403, "csrf_rejected"),
        ({**dashboard, "Origin": origin, "Content-Type": "text/plain"}, 415, "unsupported_media_type"),
    ]
    body = json.dumps({"token": _token(remote_daemon)}).encode()
    for headers, status, code in cases:
        response = remote_daemon.http_request("POST", path, body=body, headers=headers)
        assert (response.status, response.json()["code"]) == (status, code), headers
        assert "set-cookie" not in response.headers


def test_the_session_route_rejects_a_foreign_origin(remote_daemon: ContractDaemon) -> None:
    response = remote_daemon.http_request("GET", SESSION, headers={"Origin": "http://evil.example"})
    assert (response.status, response.json()["code"]) == (403, "csrf_rejected")


def test_no_log_line_holds_the_token_or_a_session_id(remote_daemon: ContractDaemon) -> None:
    token = _token(remote_daemon)
    _login(remote_daemon, {"token": "wrong-guess-value"})
    session_id = _session_id(remote_daemon)
    for cookie in (session_id, "unknown-session-value"):
        remote_daemon.http_request("GET", SESSION, headers={"Cookie": f"{SESSION_COOKIE}={cookie}"})
    headers = {**bb_browser_headers(remote_daemon), "Cookie": f"{SESSION_COOKIE}={session_id}"}
    assert remote_daemon.http_request("POST", LOGOUT, body={}, headers=headers).status == 204
    remote_daemon.stop()

    logs = [remote_daemon.log_file, *remote_daemon.home.rglob("*.log*")]
    text = "".join(path.read_text(encoding="utf-8", errors="replace") for path in logs)
    for message in ("Dashboard login failed", "Dashboard login\n", "Dashboard logout"):
        assert message in text, message
    for secret in (token, session_id, "wrong-guess-value", "unknown-session-value"):
        assert secret not in text
