"""Structured output models and response conversion for MCP tools."""

from __future__ import annotations

import inspect
import json
from collections.abc import Callable
from functools import wraps
from typing import Annotated, Any

from mcp.types import CallToolResult, TextContent
from pydantic import BaseModel


class ListOutput(BaseModel):
    active: list[dict[str, Any]]
    recent: list[dict[str, Any]]
    agents: list[str]
    profiles: dict[str, Any]


class WaitOutput(BaseModel):
    job: dict[str, Any]
    result: str
    truncated: bool
    result_path: str | None
    pending_question: dict[str, Any] | None
    failure_kind: str | None
    error: str | None
    next_target: str | None
    model: str | None
    duration_ms: int | None
    tokens: dict[str, Any]
    steps: Any
    attempts: list[dict[str, Any]]


def structured_result(function: Callable[..., Any], model: type[BaseModel]) -> Callable[..., Any]:
    @wraps(function)
    async def structured(*args: Any, **kwargs: Any) -> CallToolResult:
        text = await function(*args, **kwargs)
        return CallToolResult(content=[TextContent(type="text", text=text)], structured_content=json.loads(text))

    structured.__signature__ = inspect.signature(function, eval_str=True).replace(  # type: ignore[attr-defined]
        return_annotation=Annotated[CallToolResult, model],
    )
    return structured
