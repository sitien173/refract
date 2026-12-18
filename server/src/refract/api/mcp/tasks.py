"""MCP task extension for nonblocking wait calls."""

from __future__ import annotations

import json
import time
from collections.abc import Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any
from uuid import uuid4

from mcp.server.context import CallNext, HandlerResult, ServerRequestContext
from mcp.server.extension import Extension, MethodBinding
from mcp.shared.exceptions import MCPError
from mcp_types import CallToolRequestParams, RequestParams
from pydantic import Field

from refract.api.mcp.listing import steps_summary
from refract.api.mcp.tools import _job_response, _ready_wait_job
from refract.logging_setup import get_logger
from refract.models import OrchestrationError
from refract.scheduling.waiting import validate_job_ids
from refract.store.pool import run_db

log = get_logger("server")
_TTL_MS = 7_200_000
_POLL_MS = 10_000


def _now() -> str:
    return datetime.now(UTC).isoformat().replace("+00:00", "Z")


class _TaskParams(RequestParams):
    task_id: str = Field(alias="taskId")


@dataclass
class _Task:
    ids: list[str]
    created: str
    updated: str
    expires: float
    status: str = "working"
    result: dict[str, Any] | None = None


class WaitTasks(Extension):
    identifier = "io.modelcontextprotocol/tasks"

    def __init__(self) -> None:
        self._tasks: dict[str, _Task] = {}

    def methods(self) -> Sequence[MethodBinding]:
        return (
            MethodBinding("tasks/get", _TaskParams, self.get),
            MethodBinding("tasks/update", _TaskParams, self.update),
            MethodBinding("tasks/cancel", _TaskParams, self.cancel),
        )

    def _prune(self) -> None:
        now = time.monotonic()
        for task_id in [key for key, task in self._tasks.items() if task.expires <= now]:
            del self._tasks[task_id]

    def _find(self, task_id: str) -> _Task:
        self._prune()
        task = self._tasks.get(task_id)
        if task is None:
            raise MCPError(code=-32602, message="Unknown task ID")
        return task

    def _payload(self, task_id: str, task: _Task, result_type: str) -> dict[str, Any]:
        return {
            "resultType": result_type, "taskId": task_id, "status": task.status,
            "createdAt": task.created, "lastUpdatedAt": task.updated, "ttlMs": _TTL_MS,
            "pollIntervalMs": _POLL_MS,
        }

    def _response(self, task_id: str, task: _Task) -> dict[str, Any]:
        payload = self._payload(task_id, task, "complete")
        if task.status == "completed":
            payload["result"] = task.result
        elif task.status == "failed":
            payload["error"] = task.result
        return payload

    async def intercept_tool_call(
        self, params: CallToolRequestParams, ctx: ServerRequestContext[Any, Any], call_next: CallNext,
    ) -> HandlerResult:
        meta = (ctx.params or {}).get("_meta", {})
        capabilities = meta.get("io.modelcontextprotocol/clientCapabilities", {}) if isinstance(meta, dict) else {}
        extensions = capabilities.get("extensions", {}) if isinstance(capabilities, dict) else {}
        args = params.arguments or {}
        ids = args.get("job_ids")
        timeout = args.get("timeout_s", 3600)
        if (params.name != "wait" or not isinstance(extensions, dict) or self.identifier not in extensions
                or not isinstance(ids, list) or any(not isinstance(item, str) for item in ids)
                or type(timeout) is not int or not 0 < timeout <= 3600 or set(args) - {"job_ids", "timeout_s"}):
            return await call_next(ctx)
        try:
            ids = validate_job_ids(ids)
        except OrchestrationError:
            return await call_next(ctx)
        runtime = ctx.lifespan_context
        snapshot = await run_db(runtime.database.wait_snapshot, ids)
        if any(job is None for job, _ in snapshot):
            return await call_next(ctx)
        ready = _ready_wait_job(snapshot)
        if ready is not None:
            text = await _job_response(runtime, ready, attempts=True, structured=True)
            return {"resultType": "complete", "content": [{"type": "text", "text": text}], "structuredContent": json.loads(text)}
        self._prune()
        timestamp = _now()
        task_id = f"wait-{uuid4().hex}"
        task = _Task(ids=list(ids), created=timestamp, updated=timestamp, expires=time.monotonic() + _TTL_MS / 1000)
        self._tasks[task_id] = task
        return self._payload(task_id, task, "task")

    async def get(self, ctx: ServerRequestContext[Any, Any], params: _TaskParams) -> HandlerResult:
        task = self._find(params.task_id)
        message = None
        if task.status == "working":
            runtime = ctx.lifespan_context
            snapshot = await run_db(runtime.database.wait_snapshot, task.ids)
            if task.status != "working":
                return self._response(params.task_id, task)
            if any(job is None for job, _ in snapshot):
                task.status = "failed"
                task.result = {"code": -32602, "message": "Unknown job ID", "data": None}
            else:
                ready = _ready_wait_job(snapshot)
                if ready is not None:
                    try:
                        text = await _job_response(runtime, ready, attempts=True, structured=True)
                    except Exception:  # Task boundary must return a safe failure.
                        log.exception("Failed to render MCP task result", extra={"event": "mcp.task_failed"})
                        if task.status != "working":
                            return self._response(params.task_id, task)
                        task.result = {"code": -32603, "message": "Failed to render task result", "data": None}
                        task.status = "failed"
                    else:
                        if task.status != "working":
                            return self._response(params.task_id, task)
                        task.result = {"resultType": "complete", "content": [{"type": "text", "text": text}], "structuredContent": json.loads(text), "isError": False}
                        task.status = "completed"
                else:
                    job = snapshot[0][0]
                    attempts = await run_db(runtime.database.job_attempts, job.id)
                    if task.status != "working":
                        return self._response(params.task_id, task)
                    summary = steps_summary(attempts[-1].get("steps")) if attempts else None
                    message = f"{job.state}: {json.dumps(summary, separators=(',', ':'))}"
            if task.status != "working":
                task.updated = _now()
                task.expires = time.monotonic() + _TTL_MS / 1000
        payload = self._response(params.task_id, task)
        if message is not None:
            payload["statusMessage"] = message
        return payload

    async def cancel(self, ctx: ServerRequestContext[Any, Any], params: _TaskParams) -> HandlerResult:
        task = self._find(params.task_id)
        if task.status == "working":
            task.status = "cancelled"
            task.updated = _now()
            task.expires = time.monotonic() + _TTL_MS / 1000
        return self._payload(params.task_id, task, "complete")

    async def update(self, ctx: ServerRequestContext[Any, Any], params: _TaskParams) -> HandlerResult:
        self._find(params.task_id)
        return {}
