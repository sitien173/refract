"""The MCP application: the server instance, its lifespan and the Starlette app that mounts it."""

from __future__ import annotations

import hmac
import json
import os
import secrets
import tempfile
from collections.abc import AsyncIterator, Awaitable, Callable, Mapping
from contextlib import asynccontextmanager
from importlib.metadata import version as package_version
from pathlib import Path
from typing import Any

from mcp.server import CacheHint, MCPServer
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse
from starlette.routing import Mount
from starlette.types import ASGIApp, Receive, Scope, Send

from refract.api.http.auth import auth_routes
from refract.api.http.common import DashboardState, is_loopback_request
from refract.api.http.repos import RepoRefresher
from refract.api.http.routes import register_dashboard_routes
from refract.api.mcp.responses import _error_boundary
from refract.api.mcp.tasks import WaitTasks
from refract.api.mcp.tools import tool_definitions
from refract.config import DaemonConfig, load_config, refract_home
from refract.daemon_control import connect_host
from refract.logging_setup import configure as configure_logging
from refract.logging_setup import get_logger
from refract.runtime import Runtime
from refract.store.pool import run_db, run_sync

log = get_logger("server")

INSTRUCTIONS = """
Cycle: list(path), then submit(path, agent, prompt), then wait(job_ids), then read result.

Rules:
- Write each prompt so that the worker needs no other context.
- A wait that returns a running job is normal. Call wait again with the same job_ids.
- If wait returns pending_question, call answer(job_id, answer).
- If truncated is true, read the full result at result_path.
- To run a terminal job again, call submit(path, from_job=job_id). Add target to pin a target, or fresh=true for a new worker session.
- After failure_kind context_overflow, submit again with fresh=true.
- For a review job, pass review_of to exclude the backend and model of the reviewed jobs.
- cancel(job_id) stops a queued or running job.
- On session resume, call list(path) and reconcile active jobs before you submit.
- On targets_unavailable, wait retry_after_s seconds. For other errors, follow next_action.
- For plan state, call board_read, board_write, and board_post with the plan slug. submit(phase=N) binds a job to a board phase.
- For a host sub-agent, call open_host_job before the launch and close_host_job with its reply.
- checkpoint captures, diffs, and restores project files, inside or outside Git.
- publish_progress is for the hook only. Do not call it."""


def create_mcp(
    config: DaemonConfig | None = None,
    *,
    state: DashboardState | None = None,
    logging_overrides: Mapping[str, str] | None = None,
) -> MCPServer:
    state = state if state is not None else DashboardState()

    @asynccontextmanager
    async def lifespan(_: MCPServer) -> AsyncIterator[Runtime]:
        runtime: Runtime | None = None
        try:
            resolved = config if config is not None else await run_sync(load_config)
            if logging_overrides:
                await run_sync(configure_logging, resolved.logging, overrides=logging_overrides)
            else:
                await run_sync(configure_logging, resolved.logging)
            runtime = await run_sync(Runtime, resolved)
            await runtime.start()
            state.runtime = runtime
            yield runtime
        finally:
            state.runtime = None
            if runtime is not None:
                await runtime.close()

    schemas: dict[str, Any] = {}

    async def error_boundary(ctx: Any, call_next: Callable[[Any], Awaitable[Any]]) -> Any:
        if not schemas:
            schemas.update({tool.name: tool.input_schema for tool in await instance.list_tools()})
        return await _error_boundary(ctx, call_next, schemas)

    instance = MCPServer(
        "refract",
        title="Refract job queue",
        instructions=INSTRUCTIONS,
        version=package_version("refract"),
        lifespan=lifespan,
        middleware=[error_boundary],
        extensions=[WaitTasks()],
        subscriptions=False,
        cache_hints={"tools/list": CacheHint(ttl_ms=300_000)},
    )
    for function, options in tool_definitions():
        instance.tool(**options)(function)
    return instance


MCP_TOKEN_FILE = "mcp_token"


def _write_private_text(path: Path, content: str) -> None:
    """Atomically write a private UTF-8 text file (0600 on POSIX, folder ACL on Windows)."""
    temp = ""
    try:
        descriptor, temp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.", suffix=".tmp")
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            if os.name != "nt":
                os.fchmod(handle.fileno(), 0o600)
            handle.write(content)
            handle.flush()
        os.replace(temp, path)
    except OSError:
        if temp:
            Path(temp).unlink(missing_ok=True)
        raise


def _load_or_create_mcp_token(path: Path) -> str:
    """Return the persistent MCP bearer token, creating the private token file once if missing."""
    path.parent.mkdir(parents=True, exist_ok=True)
    token = secrets.token_hex(32)
    try:
        descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        existing = path.read_text(encoding="utf-8").strip()
        if existing:
            if os.name != "nt":
                os.chmod(path, 0o600)
            return existing
        _write_private_text(path, f"{token}\n")
        return token
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            if os.name != "nt":
                os.fchmod(handle.fileno(), 0o600)
            handle.write(f"{token}\n")
            handle.flush()
    except OSError:
        path.unlink(missing_ok=True)
        raise
    return token


def _write_daemon_file(
    path: Path, host: str, port: int, *, mcp_token: str | None = None, ask_token: str | None = None,
) -> str:
    """Atomically publish a fresh private runtime token; return it, or "" when the file cannot be written."""
    token = secrets.token_hex(32)
    payload: dict[str, Any] = {
        "token": token,
        "host": host,
        "port": port,
        "version": package_version("refract"),
        "pid": os.getpid(),
    }
    if mcp_token is not None:
        payload["mcp_token"] = mcp_token
    if ask_token is not None:
        payload["ask_token"] = ask_token
    content = json.dumps(payload)
    temp = ""
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        descriptor, temp = tempfile.mkstemp(dir=path.parent, prefix=".daemon.", suffix=".tmp")
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            if os.name != "nt":
                os.fchmod(handle.fileno(), 0o600)
            handle.write(content)
        os.replace(temp, path)
    except OSError:
        log.warning("Runtime token file was not written", exc_info=True, extra={"event": "daemon.token_file_failed"})
        if temp:
            Path(temp).unlink(missing_ok=True)
        return ""
    return token


def _remove_daemon_file(path: Path, token: str) -> None:
    """Remove the runtime token file only when this process wrote its token."""
    try:
        if json.loads(path.read_text(encoding="utf-8")).get("token") == token:
            path.unlink()
    except (OSError, ValueError, AttributeError):
        pass


def _authorized_bearer(scope: Mapping[str, Any], expected: str) -> bool:
    if not expected:
        return False
    headers = [value for name, value in scope.get("headers", ()) if name.lower() == b"authorization"]
    if len(headers) != 1:
        return False
    scheme, sep, supplied = headers[0].partition(b" ")
    if not sep or scheme.lower() != b"bearer":
        return False
    return hmac.compare_digest(supplied, expected.encode("utf-8"))


class _McpBearerAuth:
    """ASGI wrapper that enforces a bearer token on the MCP mount.

    The token is required when ``mcp_auth`` is on. In remote mode it is also required for a client that is
    not loopback and for a loopback client whose Host header is not loopback.
    """

    def __init__(self, app: ASGIApp, *, enabled: bool = False, token: str = "", remote_access: bool = False) -> None:
        self._app = app
        self._enabled = enabled
        self._token = token
        self._remote_access = remote_access

    def configure(self, *, enabled: bool, token: str, remote_access: bool = False) -> None:
        self._enabled = enabled
        self._token = token
        self._remote_access = remote_access

    def _requires_bearer(self, scope: Scope) -> bool:
        return self._enabled or (self._remote_access and not is_loopback_request(Request(scope)))

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] == "http" and self._requires_bearer(scope) and not _authorized_bearer(scope, self._token):
            response = JSONResponse(
                {"error": "Unauthorized"},
                status_code=401,
                headers={"WWW-Authenticate": "Bearer", "Cache-Control": "no-store"},
            )
            await response(scope, receive, send)
            return
        await self._app(scope, receive, send)


async def _project_roots(runtime: Any) -> list[str]:
    """Return tracked project roots plus active Coordinator progress snapshot roots."""
    roots = [project.root for project in await run_db(runtime.database.projects)]
    progress_board = getattr(runtime, "progress_board", None)
    if progress_board is not None:
        roots.extend(root for root in progress_board.roots() if root)
    return roots


def create_application(
    config: DaemonConfig | None = None,
    *,
    host: str | None = None,
    port: int | None = None,
    logging_overrides: Mapping[str, str] | None = None,
) -> Starlette:
    state = DashboardState()
    instance = create_mcp(config, state=state, logging_overrides=logging_overrides)
    config_host = getattr(config, "host", "127.0.0.1")
    mcp_application = instance.streamable_http_app(
        streamable_http_path="/mcp",
        json_response=False,
        stateless_http=False,
        session_idle_timeout=None,
        host=host or config_host,
    )
    mcp_auth_guard = _McpBearerAuth(
        mcp_application,
        enabled=bool(getattr(config, "mcp_auth", False)),
        remote_access=bool(getattr(config, "remote_access", False)),
    )
    session_manager = instance.session_manager
    home_dir = getattr(config, "home", None) or refract_home()

    @asynccontextmanager
    async def lifespan(app: Starlette) -> AsyncIterator[None]:
        token = ""
        daemon_file = home_dir / "daemon.json"
        try:
            async with session_manager.run():
                app.state.runtime = state.runtime
                resolved = config if config is not None else getattr(state.runtime, "config", None)
                active_home = getattr(resolved, "home", None) or home_dir
                daemon_file = active_home / "daemon.json"
                mcp_auth_enabled = bool(getattr(resolved, "mcp_auth", False))
                remote_access = bool(getattr(resolved, "remote_access", False))
                bearer = ""
                if mcp_auth_enabled or remote_access:
                    bearer = await run_sync(_load_or_create_mcp_token, active_home / MCP_TOKEN_FILE)
                mcp_token = bearer if mcp_auth_enabled else None
                mcp_auth_guard.configure(enabled=mcp_auth_enabled, token=bearer, remote_access=remote_access)
                state.login_token = bearer if remote_access else ""
                state.remote_access = remote_access
                ask_token = secrets.token_hex(32)
                token = await run_sync(
                    _write_daemon_file,
                    daemon_file,
                    connect_host(host or getattr(resolved, "host", config_host)),
                    port if port is not None else getattr(resolved, "port", 8765),
                    mcp_token=mcp_token,
                    ask_token=ask_token,
                )
                state.shutdown_token = token
                state.ask_token = ask_token if token else ""
                refresher: RepoRefresher | None = None
                runtime = state.runtime
                if runtime is not None:
                    async def _load_project_roots() -> list[str]:
                        return await _project_roots(runtime)

                    refresher = RepoRefresher(state.repos, _load_project_roots)
                    state.repo_refresher = refresher
                    refresher.start()
                try:
                    yield
                finally:
                    state.repo_refresher = None
                    if refresher is not None:
                        await refresher.stop()
        finally:
            app.state.runtime = None
            state.shutdown_token = ""
            state.ask_token = ""
            state.remote_access = False
            state.login_token = ""
            mcp_auth_guard.configure(enabled=False, token="")
            if token:
                await run_sync(_remove_daemon_file, daemon_file, token)

    application = Starlette(
        routes=[*auth_routes(state), *register_dashboard_routes(state), Mount("/", app=mcp_auth_guard)],
        lifespan=lifespan,
    )
    application.state.refract_dashboard = state
    application.state.mcp = instance
    return application


mcp = create_mcp()
