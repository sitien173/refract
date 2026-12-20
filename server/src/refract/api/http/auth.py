"""Dashboard login routes: login, logout, and session status for remote mode.

No route logs the token or a session ID.
"""

from __future__ import annotations

import hmac

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.actions import _drain_body
from refract.api.http.common import (
    SESSION_COOKIE,
    SESSION_MAX_AGE_S,
    DashboardState,
    api_error,
    api_json_response,
    check_csrf,
    check_same_origin_get,
    dashboard_route,
    parse_json_body,
    remote_client,
)
from refract.logging_setup import get_logger

log = get_logger("dashboard")

_COOKIE_PATH = "/dashboard"
_NO_SESSION = "No session was created."


def _is_https(request: Request) -> bool:
    return request.url.scheme.lower() == "https"


def _token_matches(state: DashboardState, supplied: object) -> bool:
    expected = state.login_token.encode("utf-8")
    if not expected or not isinstance(supplied, str):
        return False
    return hmac.compare_digest(supplied.encode("utf-8"), expected)


def auth_routes(state: DashboardState) -> list[Route]:
    async def login(request: Request) -> Response:
        csrf_err = check_csrf(request)
        if csrf_err is not None:
            await _drain_body(request)
            return csrf_err
        if not state.remote_access:
            return api_error("Login is not enabled", 404, code="login_disabled", unchanged=_NO_SESSION)
        body, body_err = await parse_json_body(request, unchanged=_NO_SESSION)
        if body_err is not None:
            return body_err
        assert body is not None
        if not _token_matches(state, body.get("token")):
            log.warning("Dashboard login failed", extra={"event": "dashboard.login_failed"})
            return api_error(
                "Invalid token",
                401,
                code="invalid_token",
                unchanged=_NO_SESSION,
                recovery="Use the MCP token from the Refract home directory on the daemon host.",
            )
        response = Response(status_code=204, headers={"Cache-Control": "no-store"})
        response.set_cookie(
            SESSION_COOKIE,
            state.sessions.create(),
            max_age=SESSION_MAX_AGE_S,
            path=_COOKIE_PATH,
            httponly=True,
            samesite="strict",
            secure=_is_https(request),
        )
        log.info("Dashboard login", extra={"event": "dashboard.login"})
        return response

    async def logout(request: Request) -> Response:
        csrf_err = check_csrf(request)
        if csrf_err is not None:
            await _drain_body(request)
            return csrf_err
        state.sessions.revoke(request.cookies.get(SESSION_COOKIE))
        response = Response(status_code=204, headers={"Cache-Control": "no-store"})
        response.delete_cookie(
            SESSION_COOKIE, path=_COOKIE_PATH, httponly=True, samesite="strict", secure=_is_https(request)
        )
        log.info("Dashboard logout", extra={"event": "dashboard.logout"})
        return response

    def session(request: Request) -> Response:
        origin_err = check_same_origin_get(request)
        if origin_err is not None:
            return origin_err
        login_required = remote_client(request)
        authenticated = login_required and state.sessions.valid(request.cookies.get(SESSION_COOKIE))
        return api_json_response({"login_required": login_required, "authenticated": authenticated})

    return [
        dashboard_route("/dashboard/api/login", login, methods=["POST"], session_required=False),
        dashboard_route("/dashboard/api/logout", logout, methods=["POST"], session_required=False),
        dashboard_route("/dashboard/api/session", session, methods=["GET"], session_required=False),
    ]
