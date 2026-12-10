"""The `profile` tool: list, get, add, edit, and delete [profiles.*] in the global or project config."""

from __future__ import annotations

from typing import Any

from refract.api.mcp.manage_common import (
    ConfigFile,
    Scope,
    effective_config,
    fail,
    fit_list,
    open_file,
    reject_arguments,
    require,
)
from refract.config import DaemonConfig, TargetSelection
from refract.config.edit import EditError
from refract.models import ProjectView
from refract.runtime import Runtime

_SHAPE = (
    "A profile agent must be a target id, a list of target ids, "
    "or {targets, timeout_s, reasoning, strategy, weights}."
)


def _selection(selection: TargetSelection) -> dict[str, Any]:
    entry = {
        "targets": list(selection.targets),
        "timeout_s": selection.timeout_s,
        "reasoning": selection.reasoning,
        "strategy": selection.strategy,
    }
    if selection.weights:
        entry["weights"] = dict(selection.weights)
    return entry


def profile_view(config: DaemonConfig, profile_id: str) -> dict[str, Any]:
    """The declared entries, the resolved routes, and the issues of one profile."""
    declaration = config.profile_declarations.get(profile_id)
    return {
        "id": profile_id,
        "extends": declaration.extends if declaration else None,
        "entries": {agent: _selection(sel) for agent, sel in (declaration.agents if declaration else {}).items()},
        "routes": {agent: _selection(sel) for agent, sel in config.profiles.get(profile_id, {}).items()},
        "issues": [
            {"agent": agent, "loc": ".".join(str(part) for part in issue.loc), "msg": issue.msg}
            for (name, agent), issue in config.profile_issues.items() if name == profile_id
        ],
    }


def _profile_ids(config: DaemonConfig) -> list[str]:
    return sorted(set(config.profile_declarations) | {name for name, _agent in config.profile_issues})


def _item(config: DaemonConfig, profile_id: str) -> dict[str, Any]:
    if profile_id not in _profile_ids(config):
        raise fail("not_found", f"No profile has id {profile_id!r}.", "Call profile with action=list.")
    return {"profile": profile_view(config, profile_id)}


def normalize_selection(
    agent: str, value: Any
) -> tuple[list[str], int | None, str | None, str | None, dict[str, int] | None]:
    """Turn an agents value into target ids and optional selection settings."""
    if isinstance(value, str):
        return [value], None, None, None, None
    if isinstance(value, list) and all(isinstance(item, str) for item in value):
        return list(value), None, None, None, None
    if (
        isinstance(value, dict)
        and "targets" in value
        and set(value) <= {"targets", "timeout_s", "reasoning", "strategy", "weights"}
    ):
        targets = [value["targets"]] if isinstance(value["targets"], str) else value["targets"]
        timeout = value.get("timeout_s")
        reasoning = value.get("reasoning")
        strategy = value.get("strategy")
        weights = value.get("weights")
        if (
            isinstance(targets, list)
            and all(isinstance(item, str) for item in targets)
            and (timeout is None or (isinstance(timeout, int) and not isinstance(timeout, bool) and timeout >= 0))
            and (reasoning is None or isinstance(reasoning, str))
            and (strategy is None or isinstance(strategy, str))
            and ("weights" not in value or isinstance(weights, dict))
        ):
            # Represent non-integers (including JSON null) as an invalid TOML
            # weight so the strict writer reports the config issue.
            normalized_weights = (
                {target: weight if type(weight) is int else 0 for target, weight in weights.items()}
                if weights is not None
                else None
            )
            return targets, timeout, reasoning or None, strategy, normalized_weights
    raise fail("invalid_request", f"agents.{agent}: {_SHAPE}")


def run_profile(
    runtime: Runtime, project: ProjectView, action: str, scope: Scope, profile_id: str,
    extends: str | None, extends_given: bool, agents: dict[str, Any] | None,
) -> dict[str, Any]:
    if action == "list":
        reject_arguments(action, id=profile_id, extends=extends_given, agents=agents)
        config = effective_config(runtime, project, scope)
        return fit_list({"default": config.default_profile}, "profiles", [profile_view(config, name) for name in _profile_ids(config)])
    require(action, id=profile_id)
    if action in {"get", "delete"}:
        reject_arguments(action, extends=extends_given, agents=agents)
    if action == "get":
        return _item(effective_config(runtime, project, scope), profile_id)
    if action == "edit" and not extends_given and not agents:
        raise fail("invalid_request", "edit requires extends or agents.")
    file = open_file(runtime, project, scope)
    try:
        _apply(file, action, profile_id, extends if extends_given else None, extends_given, agents or {})
    except EditError as exc:
        raise fail("invalid_request", str(exc)) from exc
    file.save()
    if action == "delete":
        return {"deleted": profile_id, "scope": scope}
    return _item(effective_config(runtime, project, scope), profile_id)


def _apply(
    file: ConfigFile, action: str, profile_id: str, extends: str | None, extends_given: bool, agents: dict[str, Any]
) -> None:
    document = file.document
    present = profile_id in document.profile_ids()
    if action == "add":
        if present:
            raise fail("already_exists", f"Profile {profile_id!r} already exists in this scope.", "Use action=edit.")
        document.add_profile(profile_id, {"extends": extends} if extends is not None else None)
    elif not present:
        hint = "Use action=add to define it in this scope." if file.scope == "project" else "Call profile with action=list."
        raise fail("not_found", f"Profile {profile_id!r} has no entry in this scope.", hint)
    elif action == "delete":
        references = document.profile_references(profile_id)
        if references:
            raise fail(
                "in_use", f"Profile {profile_id!r} is used by {', '.join(references)}.",
                "Change each reference, then call delete again.",
            )
        document.delete_profile(profile_id)
        return
    elif extends_given:
        document.set_profile_extends(profile_id, extends)
    for agent, value in agents.items():
        if value is None:
            document.set_profile_agent(profile_id, agent, None)
        else:
            targets, timeout, reasoning, strategy, weights = normalize_selection(agent, value)
            document.set_profile_agent(
                profile_id, agent, targets, timeout, reasoning, strategy, weights,
            )
