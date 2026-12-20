"""Validation of the title and steps that the Coordinator publishes with publish_progress."""

from __future__ import annotations

import unicodedata
from typing import Any

from refract.api.http.steps import MAX_STEP_TITLE_LENGTH, MAX_STEPS, STEP_STATUSES
from refract.models import OrchestrationError

_FORBIDDEN_TITLE_CATEGORIES = frozenset({"Cc", "Zl", "Zp"})


def validate_progress_title(value: Any, label: str) -> str:
    if not isinstance(value, str):
        raise OrchestrationError(
            f"{label} must be a string.",
            code="invalid_request",
            next_action=f"Pass {label} as a non-blank string of at most {MAX_STEP_TITLE_LENGTH} characters.",
        )
    if any(unicodedata.category(ch) in _FORBIDDEN_TITLE_CATEGORIES for ch in value):
        raise OrchestrationError(
            f"{label} must not contain control characters.",
            code="invalid_request",
            next_action=f"Remove control characters from {label} and retry.",
        )
    if not value.strip():
        raise OrchestrationError(
            f"{label} must not be blank.",
            code="invalid_request",
            next_action=f"Pass a non-blank {label}.",
        )
    if len(value) > MAX_STEP_TITLE_LENGTH:
        raise OrchestrationError(
            f"{label} must be at most {MAX_STEP_TITLE_LENGTH} characters.",
            code="invalid_request",
            next_action=f"Shorten {label} to at most {MAX_STEP_TITLE_LENGTH} characters.",
        )
    return value


def validate_progress_steps(raw_steps: Any) -> list[dict[str, str]]:
    if not isinstance(raw_steps, list) or not 1 <= len(raw_steps) <= MAX_STEPS:
        raise OrchestrationError(
            f"steps must be a list of 1 to {MAX_STEPS} items.",
            code="invalid_request",
            next_action=f"Pass between 1 and {MAX_STEPS} step objects.",
        )
    validated: list[dict[str, str]] = []
    for index, item in enumerate(raw_steps, start=1):
        if not isinstance(item, dict) or set(item) != {"title", "status"}:
            raise OrchestrationError(
                f"step {index} must have only title and status.",
                code="invalid_request",
                next_action="Give each step object only title and status keys.",
            )
        step_title = validate_progress_title(item.get("title"), f"step {index} title")
        status = item.get("status")
        if not isinstance(status, str) or status not in STEP_STATUSES:
            raise OrchestrationError(
                f"step {index} status is invalid.",
                code="invalid_request",
                next_action="Use pending, in_progress, done, skipped, or failed for each step status.",
            )
        validated.append({"title": step_title, "status": status})
    return validated
