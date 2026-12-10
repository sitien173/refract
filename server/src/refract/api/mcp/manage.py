"""The `target`, `profile`, and `agent` tools. Each one changes config or agent files through the strict writers."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Annotated, Any, Literal

from mcp.server.mcpserver import Context
from pydantic import Field

from refract.api.mcp.manage_agents import run_agent
from refract.api.mcp.manage_profiles import run_profile
from refract.api.mcp.manage_targets import run_target
from refract.api.mcp.responses import _render_payload
from refract.api.mcp.tools import _annotations, _logged_request, _runtime, _tool
from refract.store.pool import run_sync

_TARGET_DESCRIPTION = (
    "List, get, add, edit, or delete the targets in the global config or, with scope=project, the env override of a global "
    "target in <repo>/.refract/config.toml. Target responses mask env values as '***' while keeping keys; pass '***' on edit to "
    "keep a key stored in that file ('***' on add or for a key missing from that file returns invalid_request). Keep credentials "
    "in the CLI login where possible. A null value removes an optional key. delete returns in_use while a profile selects the "
    "target. Returns {targets} for list, {target,profiles} for get, add, and edit, and {deleted,scope} for delete. Errors: "
    "invalid_path, invalid_request, not_found, already_exists, in_use, config_invalid, revision_conflict, response_too_large."
)
_PROFILE_DESCRIPTION = (
    "List, get, add, edit, or delete the profiles in the global config or, with scope=project, in <repo>/.refract/config.toml. "
    "agents maps an agent name to a target id, a list of target ids, or "
    "{targets, timeout_s, reasoning, strategy, weights}; a null value removes the agent "
    "key, and extends=null removes the parent. delete returns in_use while another profile extends the profile or it is the "
    "default. Returns {default,profiles} for list, {profile} for get, add, and edit, and {deleted,scope} for delete; each "
    "profile has id, extends, entries, routes, and issues. Errors: invalid_path, invalid_request, not_found, already_exists, "
    "in_use, config_invalid, revision_conflict, response_too_large."
)
_AGENT_DESCRIPTION = (
    "List, get, add, edit, or delete agent files in ~/.refract/agents or, with scope=project, <repo>/.refract/agents. Pass the "
    "agent text as body, or as body_path, an absolute path to a UTF-8 file of at most 24000 bytes in the temporary directory. "
    "rules null means all rules, and fallback names one other agent that a profile routes. edit keeps each field that is not "
    "passed; get returns the start of a long body. delete returns in_use while a profile key or another agent's fallback names "
    "the agent. Returns {agents,invalid} for list, {agent,rules_in_effect,body,body_bytes,body_truncated} for get, "
    "{agent,references} for add and edit, and {deleted,scope} for delete. Errors: invalid_path, invalid_request, not_found, "
    "already_exists, in_use, config_invalid, revision_conflict, response_too_large."
)
_PATH = Annotated[str, Field(description="Absolute or home-relative directory inside the Git repository.", min_length=1)]
_SCOPE = Annotated[
    Literal["global", "project"],
    Field(description="global uses ~/.refract. project uses <repo>/.refract in the checkout. Default global."),
]


def _given(ctx: Context, name: str) -> bool:
    """True when the request carried the argument, so an explicit null differs from an omitted argument."""
    params = getattr(ctx.request_context, "params", None)
    arguments = params.get("arguments") if isinstance(params, Mapping) else getattr(params, "arguments", None)
    return isinstance(arguments, Mapping) and name in arguments


def _applied(operation: str) -> tuple[str, str, str]:
    return (operation, "-", f"Call the tool with action=get or list to inspect the change. The {operation.lower()} was applied.")


@_tool(
    title="Manage Targets",
    description=_TARGET_DESCRIPTION,
    annotations=_annotations("Manage Targets", read_only=False, destructive=True, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("target")
async def target(
    path: _PATH,
    action: Annotated[Literal["list", "get", "add", "edit", "delete"], Field(description="What to do.")],
    ctx: Context,
    scope: _SCOPE = "global",
    id: Annotated[str, Field(description="Target id. Required for get, add, edit, and delete.")] = "",
    values: Annotated[
        dict[str, Any] | None,
        Field(description="add and edit: backend, model, reasoning, backend_profile, system_prompt, args, max_concurrency, retry, env. scope=project accepts only env."),
    ] = None,
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    result = await run_sync(run_target, runtime, project, action, scope, id, values)
    return _render_payload(result, applied=_applied("Target change") if action in {"add", "edit", "delete"} else None)


@_tool(
    title="Manage Profiles",
    description=_PROFILE_DESCRIPTION,
    annotations=_annotations("Manage Profiles", read_only=False, destructive=True, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("profile")
async def profile(
    path: _PATH,
    action: Annotated[Literal["list", "get", "add", "edit", "delete"], Field(description="What to do.")],
    ctx: Context,
    scope: _SCOPE = "global",
    id: Annotated[str, Field(description="Profile id. Required for get, add, edit, and delete.")] = "",
    extends: Annotated[str | None, Field(description="Parent profile id. null removes the parent on edit.")] = None,
    agents: Annotated[
        dict[str, Any] | None,
        Field(
            description="Agent name to a target id, a list of target ids, or "
            "{targets, timeout_s, reasoning, strategy, weights}. null removes the agent key.",
        ),
    ] = None,
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    result = await run_sync(run_profile, runtime, project, action, scope, id, extends, _given(ctx, "extends"), agents)
    return _render_payload(result, applied=_applied("Profile change") if action in {"add", "edit", "delete"} else None)


@_tool(
    title="Manage Agents",
    description=_AGENT_DESCRIPTION,
    annotations=_annotations("Manage Agents", read_only=False, destructive=True, idempotent=False, open_world=False),
    structured_output=False,
)
@_logged_request("agent")
async def agent(
    path: _PATH,
    action: Annotated[Literal["list", "get", "add", "edit", "delete"], Field(description="What to do.")],
    ctx: Context,
    scope: _SCOPE = "global",
    name: Annotated[str, Field(description="Agent name. Required for get, add, edit, and delete.")] = "",
    description: Annotated[str, Field(description="One line that says what the agent does. Required for add.")] = "",
    body: Annotated[str, Field(description="The agent text. Pass this or body_path.")] = "",
    body_path: Annotated[str, Field(description="Absolute path to a UTF-8 file in the temporary directory.")] = "",
    rules: Annotated[list[str] | None, Field(description="Rule names. null means all rules; an empty list means none.")] = None,
    fallback: Annotated[str | None, Field(description="Name of one other agent whose profile route this agent uses. null removes it.")] = None,
) -> str:
    runtime = _runtime(ctx)
    project = await run_sync(runtime.resolve_project, path)
    result = await run_sync(
        run_agent, runtime, project, action, scope, name, description, body, body_path, rules,
        _given(ctx, "rules"), fallback, _given(ctx, "fallback"),
    )
    return _render_payload(result, applied=_applied("Agent change") if action in {"add", "edit", "delete"} else None)
