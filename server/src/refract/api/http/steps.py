"""The worker-facing `POST /steps` route for live attempt checklists."""

from __future__ import annotations

import unicodedata
from typing import Any

from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route

from refract.api.http.common import (
    DashboardState,
    error,
    json_response,
    loopback_route,
    read_worker_body,
    runtime_error,
    runtime_of,
)
from refract.scheduling.asks import AskAuthError

STEP_STATUSES: frozenset[str] = frozenset({"pending", "in_progress", "done", "skipped", "failed"})
MAX_STEPS = 12
MAX_STEP_TITLE_LENGTH = 80
_STEP_KEYS: frozenset[str] = frozenset({"title", "status"})
_FORBIDDEN_TITLE_CATEGORIES: frozenset[str] = frozenset({"Cc", "Zl", "Zp"})


def _validate_step(item: Any) -> dict[str, str] | Response:
    if not isinstance(item, dict) or set(item) != _STEP_KEYS:
        return error("each step must have only title and status", 400, code="invalid_request")

    title = item.get("title")
    status = item.get("status")
    if not isinstance(title, str):
        return error("step title must be a string", 400, code="invalid_request")
    if any(unicodedata.category(ch) in _FORBIDDEN_TITLE_CATEGORIES for ch in title):
        return error("step title must not contain control characters", 400, code="invalid_request")
    if not title.strip():
        return error("step title must not be blank", 400, code="invalid_request")
    if len(title) > MAX_STEP_TITLE_LENGTH:
        return error(
            f"step title must be at most {MAX_STEP_TITLE_LENGTH} characters",
            400,
            code="invalid_request",
        )
    if not isinstance(status, str) or status not in STEP_STATUSES:
        return error("step status is invalid", 400, code="invalid_request")

    return {"title": title, "status": status}


def _fields(body: dict[str, Any]) -> tuple[str, list[dict[str, str]]] | Response:
    token = body.get("token")
    if not isinstance(token, str) or not token:
        return error("token must be a non-empty string", 400, code="invalid_request")

    raw_steps = body.get("steps")
    if not isinstance(raw_steps, list) or not 1 <= len(raw_steps) <= MAX_STEPS:
        return error(
            f"steps must be a list of 1 to {MAX_STEPS} items", 400, code="invalid_request"
        )

    validated: list[dict[str, str]] = []
    for item in raw_steps:
        step = _validate_step(item)
        if isinstance(step, Response):
            return step
        validated.append(step)
    return token, validated


def steps_routes(state: DashboardState) -> list[Route]:
    async def steps(request: Request) -> Response:
        try:
            runtime = runtime_of(state)
        except RuntimeError:
            return runtime_error()

        body = await read_worker_body(request)
        if isinstance(body, Response):
            return body

        fields = _fields(body)
        if isinstance(fields, Response):
            return fields
        token, validated = fields

        registry = getattr(runtime, "ask_registry", None)
        if registry is None:
            return runtime_error()

        try:
            await registry.update_steps(token=token, steps=validated)
        except AskAuthError:
            return error("Forbidden", 403, code="forbidden")
        return json_response({"ok": True}, 200)

    return [loopback_route("/steps", steps, methods=["POST"])]
