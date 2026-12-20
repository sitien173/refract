"""Shared HTTP plumbing: responses, loopback guard, CSRF and body parsing."""

from __future__ import annotations

import hmac
import inspect
import ipaddress
import json
import secrets
import threading
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any, cast
from urllib.parse import SplitResult, urlsplit

from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from refract.api.http.repos import RepoMap, RepoRefresher
from refract.models import OrchestrationError
from refract.store.pool import run_sync

DASHBOARD_HEADER = "X-Refract-Dashboard"
DASHBOARD_HEADER_VALUE = "1"
RUNTIME_INACTIVE = "Refract runtime is not active"
MALFORMED_BODY = "Malformed request body"
NOTHING_MODIFIED = "Nothing was modified."


SESSION_COOKIE = "refract_session"
SESSION_MAX_AGE_S = 7 * 24 * 60 * 60


class SessionStore:
    """In-memory dashboard login sessions that expire after ``SESSION_MAX_AGE_S`` seconds.

    Session IDs are random and are compared with ``hmac.compare_digest``. A restart ends every session.
    """

    def __init__(self) -> None:
        self.clock: Callable[[], float] = time.monotonic
        self._expires: dict[str, float] = {}
        self._lock = threading.Lock()

    def create(self) -> str:
        session_id = secrets.token_urlsafe(32)
        with self._lock:
            self._purge()
            self._expires[session_id] = self.clock() + SESSION_MAX_AGE_S
        return session_id

    def valid(self, session_id: str | None) -> bool:
        with self._lock:
            self._purge()
            return self._find(session_id) is not None

    def revoke(self, session_id: str | None) -> None:
        with self._lock:
            known = self._find(session_id)
            if known is not None:
                del self._expires[known]

    def _purge(self) -> None:
        now = self.clock()
        for known in [known for known, expires in self._expires.items() if expires <= now]:
            del self._expires[known]

    def _find(self, session_id: str | None) -> str | None:
        if not session_id:
            return None
        supplied = session_id.encode("utf-8")
        match: str | None = None
        for known in self._expires:
            if hmac.compare_digest(known.encode("utf-8"), supplied):
                match = known
        return match


@dataclass
class DashboardState:
    runtime: Any = None
    remote_access: bool = False
    login_token: str = field(default="", repr=False)
    sessions: SessionStore = field(default_factory=SessionStore, repr=False)
    shutdown_token: str = ""
    ask_token: str = ""
    request_exit: Callable[[], None] | None = None
    repos: RepoMap = field(default_factory=RepoMap)
    repo_refresher: RepoRefresher | None = None

    def signal_repo_refresh(self) -> None:
        """Wake the background repo refresher if active, without waiting."""
        refresher = self.repo_refresher
        if refresher is not None:
            refresher.signal()


def json_response(value: Any, status_code: int = 200) -> Response:
    return JSONResponse(value, status_code=status_code)


def error(message: str, status_code: int, *, code: str = "", unchanged: str = "", recovery: str = "") -> Response:
    return json_response({"error": message, "code": code, "unchanged": unchanged, "recovery": recovery}, status_code)


def api_json_response(data: Any, status_code: int = 200, *, headers: dict[str, str] | None = None) -> Response:
    resp_headers = {"Cache-Control": "no-store"}
    if headers:
        resp_headers.update(headers)
    return JSONResponse(data, status_code=status_code, headers=resp_headers)


def api_error(
    message: str,
    status_code: int,
    *,
    code: str = "",
    unchanged: str = "No job was changed.",
    recovery: str = "",
    headers: dict[str, str] | None = None,
) -> Response:
    return api_json_response(
        {"error": message, "code": code, "unchanged": unchanged, "recovery": recovery},
        status_code=status_code,
        headers=headers,
    )


def map_orchestration_error(exc: OrchestrationError) -> Response:
    status_code = 400
    if exc.code == "unknown_job":
        status_code = 404
    elif exc.code == "invalid_state":
        status_code = 409
    elif exc.code == "targets_unavailable":
        status_code = 503

    headers = {}
    if exc.retry_after_s is not None:
        headers["Retry-After"] = str(exc.retry_after_s)

    return api_error(
        str(exc),
        status_code,
        code=exc.code,
        unchanged="No job was changed.",
        recovery=exc.next_action,
        headers=headers,
    )


def runtime_of(state: DashboardState) -> Any:
    if state.runtime is None:
        raise RuntimeError(RUNTIME_INACTIVE)
    return state.runtime


def runtime_error() -> Response:
    return error(
        RUNTIME_INACTIVE,
        503,
        code="runtime_unavailable",
        unchanged="No dashboard data was changed.",
        recovery="Retry after the daemon has started.",
    )


def api_runtime(state: DashboardState) -> Any | Response:
    try:
        return runtime_of(state)
    except RuntimeError:
        return api_error(
            RUNTIME_INACTIVE,
            503,
            code="runtime_unavailable",
            unchanged=NOTHING_MODIFIED,
            recovery="Retry after the daemon has started.",
        )


def _host_name(request: Request) -> str:
    return request.headers.get("host", "")


def is_loopback_host(value: str) -> bool:
    try:
        hostname = urlsplit(f"//{value}").hostname
        if hostname is None:
            return False
        if hostname.lower() == "localhost":
            return True
        return ipaddress.ip_address(hostname).is_loopback
    except ValueError:
        return False


def _is_loopback_client(request: Request) -> bool:
    try:
        return request.client is not None and ipaddress.ip_address(request.client.host).is_loopback
    except ValueError:
        return False


def is_loopback_request(request: Request) -> bool:
    """True when the client address is loopback and every Host header names a loopback host."""
    hosts = request.headers.getlist("host")
    return _is_loopback_client(request) and bool(hosts) and all(is_loopback_host(host) for host in hosts)


def _forbidden(
    unchanged: str = "No configuration was changed.",
    recovery: str = "Use a loopback browser.",
) -> Response:
    return error("Forbidden", 403, code="forbidden", unchanged=unchanged, recovery=recovery)


def loopback_route(path: str, endpoint: Callable[[Request], Awaitable[Response] | Response], methods: list[str]) -> Route:
    """Serve ``endpoint`` only to loopback clients that address a loopback host.

    The check blocks DNS-rebinding pages, which reach the daemon from a
    loopback client but under a foreign Host header.
    """

    async def guarded(request: Request) -> Response:
        if not _is_loopback_client(request) or not is_loopback_host(_host_name(request)):
            return _forbidden()
        if inspect.iscoroutinefunction(endpoint):
            return await endpoint(request)
        return await run_sync(cast(Callable[[Request], Response], endpoint), request)

    return Route(path, guarded, methods=methods)


def _dashboard_state(request: Request) -> DashboardState | None:
    state = getattr(getattr(request.scope.get("app"), "state", None), "refract_dashboard", None)
    return state if isinstance(state, DashboardState) else None


def remote_client(request: Request) -> bool:
    """True for a client that is not loopback while the daemon runs in remote mode."""
    state = _dashboard_state(request)
    return state is not None and state.remote_access and not _is_loopback_client(request)


def login_required() -> Response:
    return api_error(
        "Login required",
        401,
        code="login_required",
        unchanged=NOTHING_MODIFIED,
        recovery="Log in with the MCP token.",
    )


def dashboard_route(
    path: str,
    endpoint: Callable[[Request], Awaitable[Response] | Response],
    methods: list[str],
    *,
    session_required: bool = True,
) -> Route:
    """Serve ``endpoint`` to loopback clients as ``loopback_route`` does, and in remote mode to other clients.

    A client that is not loopback needs ``[daemon].remote_access`` and, unless ``session_required`` is false,
    a valid login session cookie. The state comes from ``app.state.refract_dashboard``; an app without it
    never serves a client that is not loopback.
    """

    async def guarded(request: Request) -> Response:
        if _is_loopback_client(request):
            if not is_loopback_host(_host_name(request)):
                return _forbidden()
        else:
            state = _dashboard_state(request)
            if state is None or not state.remote_access:
                return _forbidden()
            if session_required and not state.sessions.valid(request.cookies.get(SESSION_COOKIE)):
                return login_required()
        if inspect.iscoroutinefunction(endpoint):
            return await endpoint(request)
        return await run_sync(cast(Callable[[Request], Response], endpoint), request)

    return Route(path, guarded, methods=methods)


def _check_origin(request: Request, origin_split: SplitResult) -> Response | None:
    if not origin_split.hostname:
        return api_error("CSRF check failed: non-loopback Origin", 403, code="csrf_rejected")
    if not is_loopback_host(origin_split.hostname) and not remote_client(request):
        return api_error("CSRF check failed: non-loopback Origin", 403, code="csrf_rejected")

    origin_scheme = origin_split.scheme.lower()
    req_scheme = request.url.scheme.lower()
    if origin_scheme != req_scheme:
        return api_error("CSRF check failed: scheme mismatch", 403, code="csrf_rejected")

    origin_host = origin_split.hostname.lower()
    req_host = (request.url.hostname or "").lower()
    if origin_host != req_host:
        return api_error("CSRF check failed: host mismatch", 403, code="csrf_rejected")

    default_port = 443 if origin_scheme == "https" else 80
    try:
        origin_port = origin_split.port or default_port
    except ValueError:
        return api_error("CSRF check failed: invalid Origin port", 403, code="csrf_rejected")
    req_port = request.url.port or default_port
    if origin_port != req_port:
        return api_error("CSRF check failed: port mismatch", 403, code="csrf_rejected")

    return None


def check_csrf(request: Request) -> Response | None:
    origin = request.headers.get("origin")
    if not origin or origin.lower() == "null":
        return api_error("CSRF check failed: Origin header required", 403, code="csrf_rejected")

    origin_error = _check_origin(request, urlsplit(origin))
    if origin_error is not None:
        return origin_error

    sec_fetch_site = request.headers.get("sec-fetch-site")
    if sec_fetch_site is not None and sec_fetch_site.strip().lower() != "same-origin":
        return api_error("CSRF check failed: Sec-Fetch-Site must be same-origin", 403, code="csrf_rejected")

    dashboard_header = request.headers.get("x-refract-dashboard")
    if dashboard_header != DASHBOARD_HEADER_VALUE:
        return api_error("CSRF check failed: missing or invalid dashboard header", 403, code="csrf_rejected")

    content_type = request.headers.get("content-type", "")
    media_type = content_type.split(";")[0].strip().lower()
    if media_type != "application/json":
        return api_error("Content-Type must be application/json", 415, code="unsupported_media_type")

    return None


def check_same_origin_get(request: Request) -> Response | None:
    """Same-origin policy for GET routes that browsers call without the POST-only dashboard header.

    A foreign or opaque Origin and any Sec-Fetch-Site other than same-origin are rejected. Requests
    that carry neither header, such as non-browser clients, pass.
    """
    origin = request.headers.get("origin")
    if origin is not None:
        if origin.lower() == "null":
            return api_error("CSRF check failed: opaque Origin", 403, code="csrf_rejected", unchanged=NOTHING_MODIFIED)
        origin_error = _check_origin(request, urlsplit(origin))
        if origin_error is not None:
            return origin_error
    sec_fetch_site = request.headers.get("sec-fetch-site")
    if sec_fetch_site is not None and sec_fetch_site.strip().lower() != "same-origin":
        return api_error(
            "CSRF check failed: Sec-Fetch-Site must be same-origin", 403, code="csrf_rejected", unchanged=NOTHING_MODIFIED
        )
    return None


async def parse_json_body(request: Request, unchanged: str = "No job was changed.") -> tuple[dict[str, Any] | None, Response | None]:
    try:
        raw_body = await request.body()
    except Exception:  # noqa: BLE001 - HTTP body read boundary maps any failure to 400
        return None, api_error(MALFORMED_BODY, 400, code="invalid_request", unchanged=unchanged)

    if not raw_body:
        return {}, None

    try:
        body = json.loads(raw_body.decode("utf-8"))
    except Exception:  # noqa: BLE001 - HTTP JSON parse boundary maps any failure to 400
        return None, api_error("Malformed JSON body", 400, code="invalid_request", unchanged=unchanged)

    if not isinstance(body, dict):
        return None, api_error("JSON body must be an object", 400, code="invalid_request", unchanged=unchanged)

    return body, None


async def read_worker_body(request: Request) -> dict[str, Any] | Response:
    """Read a required UTF-8 JSON object from a worker POST request."""
    try:
        raw_body = await request.body()
    except Exception:  # noqa: BLE001  HTTP boundary turns unreadable bodies into 400
        return error(MALFORMED_BODY, 400, code="invalid_request")

    if not raw_body:
        return error(MALFORMED_BODY, 400, code="invalid_request")

    try:
        body = json.loads(raw_body.decode("utf-8"))
    except Exception:  # noqa: BLE001  HTTP boundary turns malformed UTF-8/JSON into 400
        return error(MALFORMED_BODY, 400, code="invalid_request")

    if not isinstance(body, dict):
        return error(MALFORMED_BODY, 400, code="invalid_request")

    return body
