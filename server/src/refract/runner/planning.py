"""Immutable target plan for one submitted job."""

from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from dataclasses import dataclass, replace
from types import MappingProxyType
from typing import Any

from refract.config import (
    DaemonConfig,
    RetryPolicy,
    TargetConfig,
    TargetSelection,
    validate_target_args,
)
from refract.config.models import DEFAULT_STRATEGY, NAME_PATTERN, ROUTE_STRATEGIES


def _target_identity_data(target: TargetConfig) -> dict[str, Any]:
    return {
        "id": target.id,
        "backend": target.backend,
        "model": target.model,
        "reasoning": target.reasoning,
        "args": list(target.args),
        "max_concurrency": target.max_concurrency,
    } | ({"remote_id": target.remote_id} if target.remote_id else {})


def _target_data(target: TargetConfig) -> dict[str, Any]:
    value = _target_identity_data(target)
    if target.retry != RetryPolicy():
        value["retry"] = {
            "attempts": target.retry.attempts,
            "codes": list(target.retry.codes),
            "patterns": list(target.retry.patterns),
        }
    return value


def _selection_data(selection: TargetSelection) -> dict[str, Any]:
    value: dict[str, Any] = {
        "targets": list(selection.targets),
        "timeout_s": selection.timeout_s,
        "reasoning": selection.reasoning,
        "strategy": selection.strategy,
    }
    if selection.weights:
        value["weights"] = dict(selection.weights)
    return value


def _parse_selection(value: Any) -> TargetSelection:
    if not isinstance(value, dict):
        raise ValueError("Execution plan selection must be a mapping")  # noqa: TRY004 - plan parser contract raises ValueError
    raw_targets = value.get("targets", [])
    if not isinstance(raw_targets, list):
        raise ValueError("Execution plan selection targets must be a list")  # noqa: TRY004 - plan parser contract raises ValueError
    if not all(isinstance(item, str) and item for item in raw_targets):
        raise ValueError("Execution plan target identifiers must be strings")
    target_ids = tuple(raw_targets)
    timeout_s = value.get("timeout_s", 0)
    reasoning = value.get("reasoning", "")
    strategy = value.get("strategy", DEFAULT_STRATEGY)
    weights = value.get("weights", {})
    if (
        not target_ids
        or len(set(target_ids)) != len(target_ids)
        or isinstance(timeout_s, bool)
        or not isinstance(timeout_s, int)
        or timeout_s < 0
        or not isinstance(reasoning, str)
        or not isinstance(strategy, str)
        or strategy not in ROUTE_STRATEGIES
        or not isinstance(weights, dict)
        or any(
            not isinstance(target_id, str)
            or isinstance(weight, bool)
            or not isinstance(weight, int)
            or weight < 1
            for target_id, weight in weights.items()
        )
    ):
        raise ValueError("Execution plan has an invalid target selection")
    # Pinning and filtering can remove targets after config validation.
    return TargetSelection(target_ids, timeout_s, reasoning, strategy, tuple(weights.items()))


def _parse_retry(raw: Any) -> RetryPolicy:
    if raw is None:
        return RetryPolicy()
    attempts = raw.get("attempts", 0) if isinstance(raw, dict) else None
    codes = raw.get("codes", []) if isinstance(raw, dict) else None
    patterns = raw.get("patterns", []) if isinstance(raw, dict) else None
    if (
        not isinstance(raw, dict)
        or set(raw) - {"attempts", "codes", "patterns"}
        or isinstance(attempts, bool)
        or not isinstance(attempts, int)
        or attempts < 0
        or not isinstance(codes, list)
        or not isinstance(patterns, list)
        or not all(isinstance(item, str) and item for item in [*codes, *patterns])
    ):
        raise ValueError("Execution plan target has invalid retry settings")
    return RetryPolicy(attempts, tuple(codes), tuple(patterns))


def _parse_targets(raw: Any) -> tuple[TargetConfig, ...]:
    if not isinstance(raw, list):
        raise ValueError("Execution plan targets must be a list")  # noqa: TRY004 - plan parser contract raises ValueError
    targets: list[TargetConfig] = []
    for value in raw:
        if not isinstance(value, dict):
            raise ValueError("Execution plan targets must contain mappings")  # noqa: TRY004 - plan parser contract raises ValueError
        try:
            target_id = value["id"]
            backend = value["backend"]
            args = value.get("args", [])
            max_concurrency = value.get("max_concurrency", 1)
            # Plans stored before isolated and read_only were removed must not
            # run without the restrictions they requested.
            if value.get("isolated") or value.get("read_only"):
                raise ValueError
            # Plans stored before backend_profile and system_prompt were removed parse without them.
            text_values = (value.get("model", ""), value.get("reasoning", ""), value.get("remote_id", ""))
            retry = _parse_retry(value.get("retry"))
            if (
                not isinstance(target_id, str)
                or not target_id
                or backend not in {"agy", "codex", "pi", "claude"}
                or not isinstance(args, list)
                or not all(isinstance(item, str) for item in args)
                or isinstance(max_concurrency, bool)
                or not isinstance(max_concurrency, int)
                or max_concurrency < 1
                or not all(isinstance(item, str) for item in text_values)
            ):
                raise ValueError
            validate_target_args(target_id, backend, tuple(args))
            targets.append(
                TargetConfig(
                    id=target_id,
                    backend=backend,
                    model=text_values[0],
                    reasoning=text_values[1],
                    remote_id=text_values[2],
                    args=tuple(args),
                    max_concurrency=max_concurrency,
                    retry=retry,
                )
            )
        except (KeyError, TypeError, ValueError) as exc:
            raise ValueError("Execution plan has an invalid target") from exc
    if len({target.id for target in targets}) != len(targets):
        raise ValueError("Execution plan target identifiers must be unique")
    return tuple(targets)


_EMPTY_OVERRIDES: Mapping[str, str] = MappingProxyType({})


@dataclass(slots=True, frozen=True)
class ExecutionPlan:
    profile: str
    agent: str
    selection: TargetSelection
    targets: tuple[TargetConfig, ...]
    environment_targets: tuple[str, ...] = ()
    review_of: tuple[str, ...] = ()
    excluded_targets: tuple[str, ...] = ()
    model_overrides: Mapping[str, str] = _EMPTY_OVERRIDES

    def target(self, target_id: str) -> TargetConfig:
        return next(target for target in self.targets if target.id == target_id)


def _parse_unique_strings(value: Any, label: str) -> tuple[str, ...]:
    if (
        not isinstance(value, list)
        or not all(isinstance(item, str) and item for item in value)
        or len(set(value)) != len(value)
    ):
        raise ValueError(f"Execution plan has invalid {label}")
    return tuple(value)


def _parse_model_overrides(value: Any, target_ids: set[str]) -> Mapping[str, str]:
    if value is None:
        return _EMPTY_OVERRIDES
    if (
        not isinstance(value, dict)
        or not all(
            isinstance(key, str) and key and isinstance(item, str) and item
            for key, item in value.items()
        )
        or set(value) - target_ids
    ):
        raise ValueError("Execution plan has invalid model_overrides metadata")
    return MappingProxyType(dict(value)) if value else _EMPTY_OVERRIDES


def execution_plan_data(plan: ExecutionPlan) -> dict[str, Any]:
    data: dict[str, Any] = {
        "profile": plan.profile,
        "agent": plan.agent,
        "selection": _selection_data(plan.selection),
        "targets": [_target_data(target) for target in plan.targets],
    }
    if plan.environment_targets:
        data["environment_targets"] = list(plan.environment_targets)
    if plan.review_of:
        data["review_of"] = list(plan.review_of)
        data["excluded_targets"] = list(plan.excluded_targets)
    if plan.model_overrides:
        data["model_overrides"] = dict(plan.model_overrides)
    return data


def parse_execution_plan(data: Any) -> ExecutionPlan:
    if not isinstance(data, dict):
        raise ValueError("Execution plan must be a mapping")  # noqa: TRY004 - plan parser contract raises ValueError
    if "selection" not in data:
        raise ValueError("Execution plan requires one agent selection")
    agent = str(data.get("agent", ""))
    if NAME_PATTERN.fullmatch(agent) is None:
        raise ValueError(f"Unknown agent {agent!r}")
    selection = _parse_selection(data["selection"])
    targets = _parse_targets(data.get("targets"))
    target_ids = {target.id for target in targets}
    if set(selection.targets) - target_ids:
        raise ValueError("Execution plan references unknown targets")
    raw_environment_targets = data.get("environment_targets", [])
    if (
        not isinstance(raw_environment_targets, list)
        or not all(isinstance(value, str) and value for value in raw_environment_targets)
        or len(set(raw_environment_targets)) != len(raw_environment_targets)
        or set(raw_environment_targets) - target_ids
    ):
        raise ValueError("Execution plan has invalid environment metadata")
    review_of = _parse_unique_strings(data.get("review_of", []), "review_of metadata")
    excluded_targets = _parse_unique_strings(
        data.get("excluded_targets", []), "excluded_targets metadata"
    )
    model_overrides = _parse_model_overrides(data.get("model_overrides"), target_ids)
    return ExecutionPlan(
        str(data.get("profile", "")),
        agent,
        selection,
        targets,
        tuple(raw_environment_targets),
        review_of,
        excluded_targets,
        model_overrides,
    )


class AgentUnroutedError(ValueError):
    """The selected profile maps no targets for the agent."""


class PlanConfigError(ValueError):
    """A config problem that blocks routing; the message names the loc."""

    def __init__(self, message: str, next_action: str) -> None:
        super().__init__(message)
        self.next_action = next_action


PROFILE_ACTION = "Fix the config entry named in loc."


def _profile_error(config: DaemonConfig, profile: str, agent: str | None) -> PlanConfigError | None:
    issue = config.profile_issues.get((profile, agent))
    if issue is None:
        return None
    loc = ".".join(str(part) for part in issue.loc)
    return PlanConfigError(f"{issue.msg} loc={loc}", PROFILE_ACTION)


def resolve_execution_plan(agent: str, config: DaemonConfig, profile: str) -> ExecutionPlan:
    """Route the agent through its entry in the profile."""
    mapping = config.profiles.get(profile)
    error = _profile_error(config, profile, None)
    if error is not None:
        raise error
    if mapping is None:
        raise ValueError(f"Unknown profile: {profile}")
    error = _profile_error(config, profile, agent)
    if error is not None:
        raise error
    selection = mapping.get(agent)
    if selection is None:
        raise AgentUnroutedError(f"Profile {profile!r} does not map agent {agent!r}")
    target_by_id = {target.id: target for target in config.targets}
    targets = tuple(target_by_id[value] for value in selection.targets)
    return ExecutionPlan(
        profile,
        agent,
        selection,
        targets,
        tuple(target.id for target in targets if target.env),
    )


def located_plan(plan: ExecutionPlan, remote_id: str) -> ExecutionPlan:
    """The plan with only the targets at the project location: `remote_id`, or local when empty."""
    targets = tuple(target for target in plan.targets if target.remote_id == remote_id)
    if not targets:
        location = f"on remote {remote_id}" if remote_id else "local"
        raise AgentUnroutedError(f"Profile {plan.profile!r} maps no {location} targets for agent {plan.agent!r}")
    ids = {target.id for target in targets}
    return replace(
        plan,
        selection=replace(plan.selection, targets=tuple(value for value in plan.selection.targets if value in ids)),
        targets=targets,
        environment_targets=tuple(value for value in plan.environment_targets if value in ids),
    )


def target_execution_key(target: TargetConfig) -> str:
    """The key of the target's health and sessions."""
    # Removed fields keep their former defaults so existing session keys stay stable.
    identity = {"isolated": False, "read_only": False, "backend_profile": "", "system_prompt": "", **_target_identity_data(target)}
    encoded = json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()
    return f"{target.id}:{hashlib.sha256(encoded).hexdigest()[:16]}"


__all__ = [
    "AgentUnroutedError",
    "ExecutionPlan",
    "PlanConfigError",
    "execution_plan_data",
    "located_plan",
    "parse_execution_plan",
    "resolve_execution_plan",
    "target_execution_key",
]
