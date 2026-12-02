"""The `target` tool: list, get, add, edit, and delete [[targets]] in the global or project config."""

from __future__ import annotations

from typing import Any

from refract.api.mcp.manage_common import (
    ConfigFile,
    Scope,
    effective_config,
    fail,
    fit_list,
    global_path,
    open_file,
    reject_arguments,
    require,
)
from refract.config import DaemonConfig, TargetConfig, load_config
from refract.config.edit import EditError
from refract.models import ProjectView
from refract.runtime import Runtime

TARGET_KEYS = frozenset({
    "backend", "model", "reasoning", "backend_profile", "system_prompt", "args", "max_concurrency", "retry", "env",
})
PROJECT_KEYS = frozenset({"env"})


def target_view(target: TargetConfig) -> dict[str, Any]:
    """Every field of the target, including its `env` values."""
    return {
        "id": target.id, "backend": target.backend, "model": target.model, "reasoning": target.reasoning,
        "backend_profile": target.backend_profile, "system_prompt": target.system_prompt, "args": list(target.args),
        "max_concurrency": target.max_concurrency,
        "retry": {"attempts": target.retry.attempts, "codes": list(target.retry.codes), "patterns": list(target.retry.patterns)},
        "env": dict(target.env),
    }


def routed_by(config: DaemonConfig, target_id: str) -> list[str]:
    """Each profile whose resolved routes select the target."""
    return sorted(
        profile for profile, routes in config.profiles.items()
        if any(target_id in selection.targets for selection in routes.values())
    )


def _item(config: DaemonConfig, target_id: str) -> dict[str, Any]:
    target = next((item for item in config.targets if item.id == target_id), None)
    if target is None:
        raise fail("not_found", f"No target has id {target_id!r}.", "Call target with action=list.")
    return {"target": target_view(target), "profiles": routed_by(config, target_id)}


def _check_values(scope: Scope, values: dict[str, Any] | None) -> dict[str, Any]:
    if not values:
        raise fail("invalid_request", "values must set at least one key.")
    allowed = TARGET_KEYS if scope == "global" else PROJECT_KEYS
    unsupported = sorted(set(values) - allowed)
    if unsupported:
        raise fail(
            "invalid_request",
            f"values does not accept {', '.join(unsupported)}. Accepted keys: {', '.join(sorted(allowed))}.",
        )
    return values


def run_target(
    runtime: Runtime, project: ProjectView, action: str, scope: Scope, target_id: str, values: dict[str, Any] | None
) -> dict[str, Any]:
    if action == "list":
        reject_arguments(action, id=target_id, values=values)
        config = effective_config(runtime, project, scope)
        return fit_list({}, "targets", [target_view(target) for target in config.targets])
    require(action, id=target_id)
    if action == "get":
        reject_arguments(action, values=values)
        return _item(effective_config(runtime, project, scope), target_id)
    if action == "delete":
        reject_arguments(action, values=values)
    else:
        values = _check_values(scope, values)
    if scope == "project" and target_id not in {item.id for item in load_config(global_path(runtime)).targets}:
        raise fail("not_found", f"Target {target_id!r} is not a global target.", "Call target with scope=global and action=list.")
    file = open_file(runtime, project, scope)
    try:
        _apply(file, action, target_id, values or {})
    except EditError as exc:
        raise fail("invalid_request", str(exc)) from exc
    file.save()
    if action == "delete":
        return {"deleted": target_id, "scope": scope}
    return _item(effective_config(runtime, project, scope), target_id)


def _apply(file: ConfigFile, action: str, target_id: str, values: dict[str, Any]) -> None:
    document = file.document
    present = target_id in document.target_ids()
    if action == "add":
        if present:
            raise fail("already_exists", f"Target {target_id!r} already exists in this scope.", "Use action=edit.")
        document.add_target({"id": target_id, **{key: value for key, value in values.items() if value is not None}})
        return
    if not present:
        hint = "Use action=add." if file.scope == "project" else "Call target with action=list."
        raise fail("not_found", f"Target {target_id!r} has no entry in this scope.", hint)
    if action == "edit":
        for key, value in values.items():
            document.set_target_value(target_id, key, value)
        return
    references = document.target_references(target_id) if file.scope == "global" else []
    if references:
        raise fail(
            "in_use", f"Target {target_id!r} is used by {', '.join(references)}.",
            "Edit each profile to drop the target, then call delete again.",
        )
    document.delete_target(target_id)
