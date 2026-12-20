"""Readers of the plan JSON that a job stores: the review_of IDs, the reasoning, and the target identities."""

from __future__ import annotations

import json
from typing import Any

from refract.models import OrchestrationError
from refract.runner.agy_catalog import review_identity


def plan_target_identities(plan_json: str, job_id: str) -> dict[str, tuple[str, str]]:
    try:
        data = json.loads(plan_json)
    except (TypeError, ValueError) as exc:
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} in review_of is invalid.",
            code="config_invalid",
            next_action="Inspect the listed job before retrying.",
        ) from exc
    raw_targets = data.get("targets") if isinstance(data, dict) else None
    raw_overrides = data.get("model_overrides") if isinstance(data, dict) else None
    if not isinstance(raw_targets, list) or (raw_overrides is not None and not isinstance(raw_overrides, dict)):
        detail = "is missing targets" if not isinstance(raw_targets, list) else "has invalid model_overrides"
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} in review_of {detail}.",
            code="config_invalid", next_action="Inspect the listed job before retrying.",
        )
    overrides = raw_overrides or {}
    identities: dict[str, tuple[str, str]] = {}
    for item in raw_targets:
        if not isinstance(item, dict):
            continue
        target_id, backend, model = item.get("id"), item.get("backend"), item.get("model", "")
        if isinstance(target_id, str) and target_id and isinstance(backend, str) and backend and isinstance(model, str):
            variant = overrides.get(target_id)
            effective_model = variant if isinstance(variant, str) and variant else model
            identities[target_id] = review_identity(backend, effective_model)
    return identities


def _load_plan_dict(plan_json: str, job_id: str) -> dict[str, Any]:
    if not plan_json:
        return {}
    try:
        data = json.loads(plan_json)
    except (TypeError, ValueError) as exc:
        raise OrchestrationError(
            f"Stored execution plan for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        ) from exc
    return data if isinstance(data, dict) else {}


def stored_review_of(plan_json: str, job_id: str) -> tuple[str, ...]:
    data = _load_plan_dict(plan_json, job_id)
    if "review_of" not in data:
        return ()
    raw = data["review_of"]
    if (
        not isinstance(raw, list)
        or not all(isinstance(item, str) and item.strip() for item in raw)
        or len(set(raw)) != len(raw)
    ):
        raise OrchestrationError(
            f"Stored review_of metadata for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        )
    return tuple(raw)


def stored_reasoning(plan_json: str, job_id: str) -> str:
    selection = _load_plan_dict(plan_json, job_id).get("selection")
    if not isinstance(selection, dict) or "reasoning" not in selection:
        return ""
    raw = selection["reasoning"]
    if not isinstance(raw, str):
        raise OrchestrationError(
            f"Stored reasoning metadata for job {job_id} is invalid.",
            code="config_invalid",
            next_action="Submit a new job instead of copying this one.",
        )
    return raw
