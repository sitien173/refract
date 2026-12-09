"""Failure classification and the terminal-commit fields of one attempt, shared by the attempt loop and the job runner."""

from __future__ import annotations

from typing import Any

from refract.config import TargetConfig
from refract.runner.drivers import DriverResult
from refract.runner.tokens import TokenCounters
from refract.runner.tokens import attempt_tokens as tokens_of


def failure_kind(result: DriverResult, circuit_open: bool = False) -> str | None:
    if result.outcome == "SUCCESS":
        return None
    if result.outcome == "CANCELLED":
        return "cancelled"
    if circuit_open or result.error_code == "circuit_open":
        return "circuit_open"
    if result.error_code == "context_overflow":
        return "context_overflow"
    if result.error_code == "configuration_error":
        return "request_fatal"
    return {"TARGET_FATAL": "target_fatal", "RETRYABLE": "transient"}.get(result.outcome, "request_fatal")


def attempt_outcome(
    result: DriverResult, target: TargetConfig | None, duration_ms: int | None, *,
    replay_safe: bool | None = None, circuit_open: bool = False, attempt_tokens: list[TokenCounters] | None = None,
) -> dict[str, Any]:
    """The final attempt's fields for the job's terminal commit."""
    model_name = result.model if result.model is not None else (target.model if target else "")
    outcome: dict[str, Any] = {
        "failure_kind": failure_kind(result, circuit_open),
        "model": model_name or "",
        "duration_ms": duration_ms,
        "tokens": tokens_of(attempt_tokens[-1] if attempt_tokens else None),
    }
    if replay_safe is not None:
        outcome["replay_safe"] = replay_safe
    return outcome
