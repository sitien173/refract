"""Read-only Telegram Mini App HTTP gateway."""

from __future__ import annotations

import ipaddress
import math
import threading
import time
from collections import deque
from collections.abc import Callable
from pathlib import Path
from typing import Any, Literal, Protocol
from urllib.parse import unquote, urlsplit

from pydantic import BaseModel, ConfigDict, ValidationError, field_validator
from starlette.applications import Starlette
from starlette.datastructures import Headers, MutableHeaders
from starlette.middleware import Middleware
from starlette.requests import Request
from starlette.responses import FileResponse, Response
from starlette.routing import Route
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from refract import daemon_control
from refract.api.http.common import NOTHING_MODIFIED, api_error, api_json_response
from refract.config.models import TelegramConfig
from refract.daemon_client import ApiError, DaemonClient, DaemonUnavailable
from refract.logging_setup import get_logger
from refract.store.pool import run_sync
from refract.telegram.initdata import DEFAULT_MAX_AGE_S, InitDataError, validate_init_data

log = get_logger("telegram.gateway")

API_PREFIX = "/dashboard/api"
MINIAPP_PREFIX = "/miniapp"
DEFAULT_MINIAPP_STATIC_DIR = Path(__file__).resolve().parents[1] / "dashboard_static" / "miniapp"
RATE_LIMIT_MAX_REQUESTS = 120
RATE_LIMIT_WINDOW_S = 60.0
_ALLOWED_METHODS = frozenset({"GET"})
_DEFAULT_HTTPS_PORT = 443
_FORBIDDEN_HOST_CHARS = frozenset("/?#@\\")
_VALID_STATS_DAYS = frozenset({1, 7, 30, 365})
_MAX_JOBS_LIMIT = 200
_MAX_TZ_OFFSET_MINUTES = 1440
_QUOTA_STATUSES = frozenset(
    {"ok", "disabled", "no_login", "login_expired", "unavailable", "error"}
)
_FIXED_API_ERROR_MESSAGES: dict[int, str] = {
    400: "Invalid request.",
    401: "Unauthorized.",
    403: "Forbidden.",
    404: "Requested resource was not found.",
    409: "Request could not be completed.",
    429: "Too many requests.",
    503: "Refract daemon is unavailable.",
}

type JsonNumber = int | float
type StepStatus = Literal["pending", "in_progress", "done", "skipped", "failed"]


class GatewayDaemonClient(Protocol):
    """Read-only daemon client surface used by the Telegram gateway."""

    def overview(self) -> dict[str, Any]: ...

    def live(self) -> dict[str, Any]: ...

    def jobs(self, **filters: str | int | None) -> dict[str, Any]: ...

    def job(self, job_id: str) -> dict[str, Any]: ...

    def stats(self, days: int = 7, tz_offset_minutes: int | None = None) -> dict[str, Any]: ...

    def quotas(self) -> dict[str, Any]: ...

    def targets(self) -> dict[str, Any]: ...


class _GatewayModel(BaseModel):
    model_config = ConfigDict(extra="ignore", strict=True, allow_inf_nan=False)


class _PendingQuestionModel(_GatewayModel):
    question_id: str
    text: str


class _StepModel(_GatewayModel):
    title: str
    status: StepStatus


class _ActiveCountsModel(_GatewayModel):
    running: JsonNumber
    queued: JsonNumber


class _OverviewStepsSummaryModel(_GatewayModel):
    done: JsonNumber
    total: JsonNumber
    current: str | None


class _OverviewActiveJobModel(_GatewayModel):
    id: str
    state: str
    agent: str | None
    profile: str | None
    target: str | None
    project_root: str | None
    created_at: str
    started_at: str | None
    attempt_seq: JsonNumber | None
    attempt_started_at: str | None
    timeout_s: JsonNumber
    deadline_at: str | None
    steps: _OverviewStepsSummaryModel | None
    pending_question: _PendingQuestionModel | None


class _OverviewFailureJobModel(_GatewayModel):
    id: str
    agent: str | None
    target: str | None
    failure_kind: str | None
    finished_at: str


class _OverviewRecentFailuresModel(_GatewayModel):
    since: str
    count: JsonNumber
    jobs: list[_OverviewFailureJobModel]


class _OverviewResponseModel(_GatewayModel):
    now: str
    counts: _ActiveCountsModel
    active: list[_OverviewActiveJobModel]
    recent_failures: _OverviewRecentFailuresModel


class _LiveEventModel(_GatewayModel):
    seq: JsonNumber
    ts: JsonNumber | str | None
    kind: str
    text: str


class _LiveJobModel(_GatewayModel):
    id: str
    state: str
    agent: str | None
    profile: str | None
    target: str | None
    model: str | None
    project_root: str | None
    started_at: str | None
    updated_at: str
    steps: list[_StepModel] | None
    events_committed: JsonNumber
    pending_question: bool
    latest: list[_LiveEventModel]


class _LiveResponseModel(_GatewayModel):
    generated_at: str
    counts: _ActiveCountsModel
    jobs: list[_LiveJobModel]


class _JobSummaryModel(_GatewayModel):
    id: str
    state: str
    project_id: str | None
    project_root: str | None
    repo_root: str | None = None
    branch: str | None = None
    removed: bool | None = None
    agent: str | None
    profile: str | None
    target: str | None
    session: str | None
    from_job: str
    failure_kind: str | None
    created_at: str
    updated_at: str


class _JobProjectOptionModel(_GatewayModel):
    id: str
    root: str


class _RepoWorktreeOptionModel(_GatewayModel):
    project_id: str
    root: str
    branch: str
    removed: bool


class _RepoOptionModel(_GatewayModel):
    root: str
    worktrees: list[_RepoWorktreeOptionModel]


class _JobOptionsModel(_GatewayModel):
    states: list[str]
    projects: list[_JobProjectOptionModel]
    repos: list[_RepoOptionModel] | None = None
    agents: list[str]
    targets: list[str]


class _JobPageResponseModel(_GatewayModel):
    jobs: list[_JobSummaryModel]
    next_cursor: str | None
    options: _JobOptionsModel


class _JobResultModel(_GatewayModel):
    text: str | None
    error: str | None
    failure_kind: str | None
    model: str | None
    duration_ms: JsonNumber | None
    tokens: dict[str, JsonNumber | None]


class _AttemptTokensModel(_GatewayModel):
    context_used: JsonNumber | None = None
    context_window: JsonNumber | None = None
    input: JsonNumber | None = None
    output: JsonNumber | None = None
    cache_read: JsonNumber | None = None
    cache_write: JsonNumber | None = None


class _AttemptModel(_GatewayModel):
    seq: JsonNumber
    reason: str
    target: str
    backend: str
    model: str | None
    state: str
    failure_kind: str | None
    started_at: str
    finished_at: str | None
    duration_ms: JsonNumber | None
    replay_safe: bool
    tokens: _AttemptTokensModel | None = None


class _JobDetailResponseModel(_JobSummaryModel):
    started_at: str | None
    finished_at: str | None
    prompt: str
    result: _JobResultModel
    pending_question: _PendingQuestionModel | None
    steps: list[_StepModel] | None = None
    attempts: list[_AttemptModel] | None = None
    timeout_s: JsonNumber | None = None
    target_count: JsonNumber | None = None
    reasoning: str | None = None


class _TokenTotalsModel(_GatewayModel):
    input: JsonNumber
    uncached_input: JsonNumber
    output: JsonNumber
    cache_read: JsonNumber
    cache_write: JsonNumber
    jobs: JsonNumber
    cache_hit_ratio: JsonNumber


class _StatsBreakdownRowModel(_GatewayModel):
    profile: str
    agent: str
    target: str
    state: str
    jobs: JsonNumber


class _StatsDailyEntryModel(_GatewayModel):
    succeeded: JsonNumber
    failed: JsonNumber


class _StatsWorkDelegatedModel(_GatewayModel):
    by_agent: dict[str, dict[str, JsonNumber]]
    by_state: dict[str, JsonNumber]
    breakdown: list[_StatsBreakdownRowModel]
    worker_hours: JsonNumber
    success_rate: JsonNumber
    daily: dict[str, _StatsDailyEntryModel]


class _StatsFailoverSavesModel(_GatewayModel):
    skipped_targets: JsonNumber
    retries: JsonNumber
    attempts_by_reason: dict[str, JsonNumber]
    unknown_skipped_targets: JsonNumber
    unknown_attempts: JsonNumber


class _StatsTokensModel(_GatewayModel):
    total: _TokenTotalsModel
    by_backend: dict[str, _TokenTotalsModel]
    by_model: dict[str, _TokenTotalsModel]
    by_target: dict[str, _TokenTotalsModel]


class _StatsResponseModel(_GatewayModel):
    days: JsonNumber
    work_delegated: _StatsWorkDelegatedModel
    failover_saves: _StatsFailoverSavesModel
    tokens: _StatsTokensModel


class _QuotaWindowModel(_GatewayModel):
    id: str
    label: str
    used_percent: JsonNumber
    window_minutes: JsonNumber | None
    resets_at: str | None


class _ProviderQuotaModel(_GatewayModel):
    id: str
    label: str
    status: str
    stale: bool
    fetched_at: str | None
    hint: str | None
    windows: list[_QuotaWindowModel]

    @field_validator("status")
    @classmethod
    def _normalize_status(cls, value: str) -> str:
        return value if value in _QUOTA_STATUSES else "error"


class _QuotasResponseModel(_GatewayModel):
    probing: bool
    providers: list[_ProviderQuotaModel]


class _TargetViewModel(_GatewayModel):
    id: str
    model: str
    backend: str
    max_concurrency: JsonNumber
    active: JsonNumber
    healthy: bool
    circuit_open_until: str
    breaker_state: str
    cooldown_s: JsonNumber
    probing: bool


class _ConfigHealthModel(_GatewayModel):
    attempted_at: str
    successful_at: str
    source_path: str
    modification_time: str
    revision: str
    valid: bool
    latest_error: str
    last_known_good_revision: str


class _TargetsResponseModel(_GatewayModel):
    targets: list[_TargetViewModel]
    config: _ConfigHealthModel


def _gateway_error(
    message: str,
    status_code: int,
    *,
    code: str,
    recovery: str = "",
    headers: dict[str, str] | None = None,
) -> Response:
    response_headers = {"X-Content-Type-Options": "nosniff"}
    if headers:
        response_headers.update(headers)
    return api_error(
        message,
        status_code,
        code=code,
        unchanged=NOTHING_MODIFIED,
        recovery=recovery,
        headers=response_headers,
    )


def _gateway_json(data: dict[str, Any]) -> Response:
    return api_json_response(data, headers={"X-Content-Type-Options": "nosniff"})


def _parse_port(port_text: str) -> int | None:
    if not (1 <= len(port_text) <= 5 and port_text.isascii() and port_text.isdigit()):
        return None
    port = int(port_text)
    if not 1 <= port <= 65535:
        return None
    return port


def _parse_host_header(raw_value: str) -> tuple[str, int] | None:
    """Parse an HTTP Host header into (normalized_hostname, port) or None."""
    if not raw_value:
        return None
    if any(ord(ch) <= 0x20 or ord(ch) == 0x7F or ch in _FORBIDDEN_HOST_CHARS for ch in raw_value):
        return None

    if raw_value.startswith("["):
        end_bracket = raw_value.find("]")
        if end_bracket == -1:
            return None
        raw_ip = raw_value[1:end_bracket]
        rest = raw_value[end_bracket + 1 :]
        try:
            normalized_ip = str(ipaddress.ip_address(raw_ip))
        except ValueError:
            return None
        if not rest:
            return normalized_ip, _DEFAULT_HTTPS_PORT
        if not rest.startswith(":"):
            return None
        port = _parse_port(rest[1:])
        return None if port is None else (normalized_ip, port)

    if "[" in raw_value or "]" in raw_value:
        return None

    host_part, sep, port_part = raw_value.partition(":")
    if ":" in port_part:
        return None
    if sep:
        port = _parse_port(port_part)
        if port is None:
            return None
    else:
        port = _DEFAULT_HTTPS_PORT

    hostname = host_part.lower().removesuffix(".")
    if not hostname or hostname.endswith("."):
        return None
    return hostname, port


def _expected_host_port(public_url: str) -> tuple[str, int]:
    cleaned = public_url.strip()
    parsed = urlsplit(cleaned)
    try:
        port = parsed.port
    except ValueError as exc:
        raise ValueError("Invalid telegram public_url") from exc
    if (
        parsed.scheme.lower() != "https"
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
    ):
        raise ValueError("Invalid telegram public_url")

    raw_hostname = parsed.hostname.lower()
    try:
        normalized_host = str(ipaddress.ip_address(raw_hostname))
    except ValueError:
        normalized_host = raw_hostname.removesuffix(".")
        if not normalized_host or normalized_host.endswith("."):
            raise ValueError("Invalid telegram public_url") from None

    return normalized_host, (port if port is not None else _DEFAULT_HTTPS_PORT)


def _is_api_path(path: str) -> bool:
    return path == API_PREFIX or path.startswith(f"{API_PREFIX}/")


class _SlidingWindowLimiter:
    """Global sliding-window limiter over a monotonic clock."""

    def __init__(
        self,
        *,
        max_requests: int = RATE_LIMIT_MAX_REQUESTS,
        window_s: float = RATE_LIMIT_WINDOW_S,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._max_requests = max_requests
        self._window_s = window_s
        self._clock = clock
        self._timestamps: deque[float] = deque()
        self._lock = threading.Lock()

    def check(self) -> int | None:
        """Record a request if under the limit; otherwise return Retry-After seconds."""
        now = self._clock()
        cutoff = now - self._window_s
        with self._lock:
            while self._timestamps and self._timestamps[0] <= cutoff:
                self._timestamps.popleft()
            if len(self._timestamps) >= self._max_requests:
                wait_s = max(0.0, (self._timestamps[0] + self._window_s) - now)
                return max(1, math.ceil(wait_s))
            self._timestamps.append(now)
            return None


class _GatewayGuardMiddleware:
    """Enforce Host, rate limit, Telegram initData auth, HTTP method, and security headers."""

    def __init__(
        self,
        app: ASGIApp,
        *,
        expected_host_port: tuple[str, int],
        allowed_user_id: int,
        bot_token: str,
        limiter: _SlidingWindowLimiter,
        now: Callable[[], float] | None = None,
    ) -> None:
        self._app = app
        self._expected_host_port = expected_host_port
        self._allowed_user_id = allowed_user_id
        self._bot_token = bot_token
        self._limiter = limiter
        self._now = now

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self._app(scope, receive, send)
            return

        headers = Headers(scope=scope)
        path = scope.get("path", "")
        method = scope.get("method", "")

        rejection = self._check_request(headers, path, method)
        if rejection is not None:
            await rejection(scope, receive, send)
            return

        async def send_with_security_headers(message: Message) -> None:
            if message["type"] == "http.response.start":
                response_headers = MutableHeaders(scope=message)
                response_headers.setdefault("Cache-Control", "no-store")
                response_headers.setdefault("X-Content-Type-Options", "nosniff")
            await send(message)

        await self._app(scope, receive, send_with_security_headers)

    def _check_request(self, headers: Headers, path: str, method: str) -> Response | None:
        host_values = headers.getlist("host")
        if len(host_values) != 1:
            return _gateway_error("Forbidden", 403, code="forbidden")
        parsed_host = _parse_host_header(host_values[0])
        if parsed_host != self._expected_host_port:
            return _gateway_error("Forbidden", 403, code="forbidden")

        if _is_api_path(path):
            retry_after = self._limiter.check()
            if retry_after is not None:
                return _gateway_error(
                    "Too many requests.",
                    429,
                    code="rate_limited",
                    recovery="Wait before retrying.",
                    headers={"Retry-After": str(retry_after)},
                )

            init_data_values = headers.getlist("x-telegram-init-data")
            if len(init_data_values) != 1:
                return _gateway_error(
                    "Unauthorized.",
                    401,
                    code="unauthorized",
                    recovery="Open the mini app from Telegram.",
                )
            current_time = self._now() if self._now is not None else None
            try:
                user_id = validate_init_data(
                    init_data_values[0],
                    self._bot_token,
                    max_age_s=DEFAULT_MAX_AGE_S,
                    now=current_time,
                )
            except InitDataError:
                log.warning(
                    "Rejected Telegram gateway request with invalid initData",
                    extra={"event": "telegram.gateway.unauthorized"},
                )
                return _gateway_error(
                    "Unauthorized.",
                    401,
                    code="unauthorized",
                    recovery="Open the mini app from Telegram.",
                )
            if user_id != self._allowed_user_id:
                log.warning(
                    "Rejected Telegram gateway request for unauthorized user",
                    extra={"event": "telegram.gateway.forbidden_user"},
                )
                return _gateway_error("Forbidden", 403, code="forbidden")

        if method not in _ALLOWED_METHODS:
            return _gateway_error(
                "Method not allowed.",
                405,
                code="method_not_allowed",
                headers={"Allow": "GET"},
            )

        return None


def _map_daemon_api_error(exc: ApiError) -> Response:
    status = exc.status if 400 <= exc.status <= 599 else 502
    code = exc.code or "daemon_error"
    message = _FIXED_API_ERROR_MESSAGES.get(status, "Daemon request failed.")
    return _gateway_error(message, status, code=code)


async def _call_and_project(
    model_cls: type[_GatewayModel],
    call: Callable[..., dict[str, Any]],
    /,
    *args: Any,
    **kwargs: Any,
) -> Response:
    try:
        raw = await run_sync(call, *args, **kwargs)
    except DaemonUnavailable:
        return _gateway_error(
            "Refract daemon is unavailable.",
            503,
            code="daemon_unavailable",
            recovery="Start the Refract daemon and try again.",
        )
    except ApiError as exc:
        return _map_daemon_api_error(exc)

    try:
        projected = model_cls.model_validate(raw).model_dump(exclude_unset=True)
    except ValidationError:
        log.warning(
            "Daemon returned payload that failed gateway schema validation",
            extra={
                "event": "telegram.gateway.invalid_daemon_response",
                "schema": model_cls.__name__,
            },
        )
        return _gateway_error(
            "Daemon returned an invalid response.",
            502,
            code="invalid_response",
        )
    return _gateway_json(projected)


def _parse_jobs_filters(request: Request) -> dict[str, str | int] | Response:
    filters: dict[str, str | int] = {}
    state = request.query_params.get("state")
    if state:
        filters["state"] = state
    cursor = request.query_params.get("cursor")
    if cursor:
        filters["cursor"] = cursor
    raw_limit = request.query_params.get("limit")
    if raw_limit is not None and raw_limit != "":
        try:
            limit_val = int(raw_limit)
        except ValueError:
            return _gateway_error("limit must be an integer.", 400, code="invalid_request")
        if limit_val <= 0 or limit_val > _MAX_JOBS_LIMIT:
            return _gateway_error(
                f"limit must be between 1 and {_MAX_JOBS_LIMIT}.",
                400,
                code="invalid_request",
            )
        filters["limit"] = limit_val
    return filters


def _parse_stats_params(request: Request) -> tuple[int, int] | Response:
    raw_days = request.query_params.get("days")
    if raw_days is None:
        days = 7
    else:
        try:
            days = int(raw_days)
        except ValueError:
            return _gateway_error(
                "days must be one of 1, 7, 30, or 365.", 400, code="invalid_request"
            )
        if days not in _VALID_STATS_DAYS:
            return _gateway_error(
                "days must be one of 1, 7, 30, or 365.", 400, code="invalid_request"
            )

    raw_tz = request.query_params.get("tz_offset_minutes")
    if raw_tz is None:
        tz_offset = 0
    else:
        try:
            tz_offset = int(raw_tz)
        except ValueError:
            return _gateway_error(
                "tz_offset_minutes must be an integer.", 400, code="invalid_request"
            )
        if not -_MAX_TZ_OFFSET_MINUTES <= tz_offset <= _MAX_TZ_OFFSET_MINUTES:
            return _gateway_error(
                "tz_offset_minutes must be between -1440 and 1440.",
                400,
                code="invalid_request",
            )

    return days, tz_offset


def _api_routes(client: GatewayDaemonClient) -> list[Route]:
    async def overview(_request: Request) -> Response:
        return await _call_and_project(_OverviewResponseModel, client.overview)

    async def live(_request: Request) -> Response:
        return await _call_and_project(_LiveResponseModel, client.live)

    async def jobs(request: Request) -> Response:
        filters = _parse_jobs_filters(request)
        if isinstance(filters, Response):
            return filters
        return await _call_and_project(_JobPageResponseModel, client.jobs, **filters)

    async def job_detail(request: Request) -> Response:
        return await _call_and_project(
            _JobDetailResponseModel, client.job, request.path_params["job_id"]
        )

    async def stats(request: Request) -> Response:
        parsed = _parse_stats_params(request)
        if isinstance(parsed, Response):
            return parsed
        days, tz_offset = parsed
        return await _call_and_project(
            _StatsResponseModel,
            client.stats,
            days=days,
            tz_offset_minutes=tz_offset,
        )

    async def quotas(_request: Request) -> Response:
        return await _call_and_project(_QuotasResponseModel, client.quotas)

    async def targets(_request: Request) -> Response:
        return await _call_and_project(_TargetsResponseModel, client.targets)

    return [
        Route(f"{API_PREFIX}/overview", overview, methods=["GET"]),
        Route(f"{API_PREFIX}/live", live, methods=["GET"]),
        Route(f"{API_PREFIX}/jobs", jobs, methods=["GET"]),
        Route(f"{API_PREFIX}/jobs/{{job_id}}", job_detail, methods=["GET"]),
        Route(f"{API_PREFIX}/stats", stats, methods=["GET"]),
        Route(f"{API_PREFIX}/quotas", quotas, methods=["GET"]),
        Route(f"{API_PREFIX}/targets", targets, methods=["GET"]),
    ]


def _has_traversal(relative_path: str, raw_path: bytes | None) -> bool:
    if "\x00" in relative_path or "\\" in relative_path:
        return True
    if ".." in relative_path.split("/"):
        return True
    if relative_path and (Path(relative_path).is_absolute() or Path(relative_path).drive):
        return True
    if raw_path:
        raw_text = raw_path.decode("latin1")
        decoded_raw = unquote(raw_text)
        for candidate in (raw_text, decoded_raw):
            if "\x00" in candidate or "\\" in candidate or ".." in candidate.split("/"):
                return True
    return False


def _miniapp_routes(static_dir: Path) -> list[Route]:
    def shell(request: Request) -> Response:
        relative = request.path_params.get("path", "")
        if _has_traversal(relative, request.scope.get("raw_path")):
            return _gateway_error("Not found.", 404, code="not_found")
        try:
            root = static_dir.resolve(strict=True)
            index = (root / "index.html").resolve(strict=True)
        except (OSError, RuntimeError, ValueError):
            return _gateway_error("Not found.", 404, code="not_found")
        if not index.is_relative_to(root) or not index.is_file():
            return _gateway_error("Not found.", 404, code="not_found")
        return FileResponse(
            index,
            media_type="text/html",
            headers={
                "Cache-Control": "no-cache",
                "X-Content-Type-Options": "nosniff",
            },
        )

    def asset(request: Request) -> Response:
        relative = request.path_params.get("path", "")
        if not relative or _has_traversal(relative, request.scope.get("raw_path")):
            return _gateway_error("Not found.", 404, code="not_found")
        try:
            root = (static_dir / "assets").resolve(strict=True)
            target = (root / relative).resolve(strict=True)
        except (OSError, RuntimeError, ValueError):
            return _gateway_error("Not found.", 404, code="not_found")
        if not target.is_relative_to(root) or not target.is_file():
            return _gateway_error("Not found.", 404, code="not_found")
        return FileResponse(
            target,
            headers={
                "Cache-Control": "no-store",
                "X-Content-Type-Options": "nosniff",
            },
        )

    return [
        Route(f"{MINIAPP_PREFIX}/assets", asset, methods=["GET"]),
        Route(f"{MINIAPP_PREFIX}/assets/{{path:path}}", asset, methods=["GET"]),
        Route(MINIAPP_PREFIX, shell, methods=["GET"]),
        Route(f"{MINIAPP_PREFIX}/", shell, methods=["GET"]),
        Route(f"{MINIAPP_PREFIX}/{{path:path}}", shell, methods=["GET"]),
    ]


class _GatewayDaemonClient(DaemonClient):
    """Read-only DaemonClient that discovers only host and port from daemon.json."""

    def endpoint(self) -> tuple[str, int] | None:
        return daemon_control.read_daemon_endpoint()


def _not_found_handler(_request: Request, _exc: Exception) -> Response:
    return _gateway_error("Not found.", 404, code="not_found")


def _method_not_allowed_handler(_request: Request, _exc: Exception) -> Response:
    return _gateway_error(
        "Method not allowed.",
        405,
        code="method_not_allowed",
        headers={"Allow": "GET"},
    )


def create_gateway_app(
    config: TelegramConfig,
    bot_token: str,
    *,
    client: GatewayDaemonClient | None = None,
    static_dir: Path | None = None,
    clock: Callable[[], float] = time.monotonic,
    now: Callable[[], float] | None = None,
) -> Starlette:
    """Create the read-only Starlette app for the Telegram Mini App gateway."""
    expected_host_port = _expected_host_port(config.public_url)
    limiter = _SlidingWindowLimiter(clock=clock)
    daemon_client: GatewayDaemonClient = (
        client if client is not None else _GatewayDaemonClient()
    )
    resolved_static_dir = static_dir if static_dir is not None else DEFAULT_MINIAPP_STATIC_DIR

    app = Starlette(
        routes=[
            *_api_routes(daemon_client),
            *_miniapp_routes(resolved_static_dir),
        ],
        middleware=[
            Middleware(
                _GatewayGuardMiddleware,
                expected_host_port=expected_host_port,
                allowed_user_id=config.user_id,
                bot_token=bot_token,
                limiter=limiter,
                now=now,
            ),
        ],
        exception_handlers={
            404: _not_found_handler,
            405: _method_not_allowed_handler,
        },
    )
    app.router.redirect_slashes = False
    return app


__all__ = [
    "API_PREFIX",
    "DEFAULT_MINIAPP_STATIC_DIR",
    "MINIAPP_PREFIX",
    "RATE_LIMIT_MAX_REQUESTS",
    "RATE_LIMIT_WINDOW_S",
    "GatewayDaemonClient",
    "create_gateway_app",
]
