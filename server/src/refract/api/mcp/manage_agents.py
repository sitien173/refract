"""The `agent` tool: list, get, add, edit, and delete agent files in the global or project scope."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from refract.agent_files import (
    AgentFileError,
    agents_directory,
    current_agent,
    delete_agent,
    read_body_path,
    write_agent,
)
from refract.agents import load_catalog
from refract.api.mcp.listing import agent_entries, agent_entry
from refract.api.mcp.manage_common import (
    Scope,
    fail,
    fit_list,
    global_path,
    reject_arguments,
    require,
)
from refract.api.mcp.responses import _fits_response, _json
from refract.config.edit import ConfigDocument, DocumentError
from refract.config.write import project_config_path
from refract.models import OrchestrationError, ProjectView
from refract.runtime import Runtime

MAX_INVALID_SHOWN = 20


def _error(exc: AgentFileError) -> OrchestrationError:
    """Map a refused agent file operation to the tool error that DESIGN.md names."""
    if exc.code == "invalid":
        code = "invalid_request" if exc.loc in {"name", "body_path", "path"} else "config_invalid"
        where = f" loc={exc.loc}" if exc.loc else ""
        return fail(code, f"{exc}{where}", "Correct the value at loc and call the tool again.")
    if exc.code == "in_use":
        return fail(
            "in_use", f"{exc} References: {', '.join(exc.references)}.",
            "Remove each reference, then call delete again.",
        )
    if exc.code in {"not_found", "already_exists"}:
        return fail(exc.code, str(exc), "Call agent with action=list." if exc.code == "not_found" else "Use action=edit.")
    if exc.code == "locked":
        return fail("revision_conflict", "Another writer holds the agent lock.", "Call the tool again.")
    return fail("internal_error", str(exc), "Check the file permissions, then retry once.")


def _profile_key_references(runtime: Runtime, project: ProjectView, scope: Scope, name: str) -> list[str]:
    """Each profile key that names the agent, in the global config and in the project configs that apply."""
    files = [("global", global_path(runtime))]
    roots = [Path(item.root) for item in runtime.database.projects()] if scope == "global" else [Path(project.root)]
    files += [(root.as_posix(), project_config_path(root)) for root in roots]
    found: list[str] = []
    for label, path in files:
        try:
            document = ConfigDocument.parse(path.read_bytes())
        except (OSError, DocumentError):
            continue
        found += [f"{label}:{reference}" for reference in document.agent_references(name)]
    return found


def _body_text(body: str, body_path: str) -> str | None:
    if body and body_path:
        raise fail("invalid_request", "Pass body or body_path, not both.")
    if body_path:
        try:
            return read_body_path(body_path)
        except AgentFileError as exc:
            raise _error(exc) from exc
    return body or None


def _get(runtime: Runtime, home: Path, root: Path | None, name: str) -> dict[str, Any]:
    catalog = load_catalog(home, root)
    agent = catalog.agents.get(name)
    if agent is None:
        issue = next((i for i in catalog.issues if i.path.parent.name == "agents" and i.path.stem == name), None)
        if issue is not None:
            raise fail("config_invalid", f"{issue.msg} loc={'.'.join(str(p) for p in issue.loc[1:])}", "Fix the agent file.")
        raise fail("not_found", f"No agent is named {name!r}.", "Call agent with action=list.")
    rules = list(agent.rules) if agent.rules is not None else sorted(catalog.rules)

    def build(text: str) -> dict[str, Any]:
        return {
            "agent": agent_entry(agent), "rules_in_effect": rules, "body": text,
            "body_bytes": len(agent.body.encode("utf-8")), "body_truncated": text != agent.body,
        }

    low, high = 0, len(agent.body)
    while low < high:
        middle = (low + high + 1) // 2
        if _fits_response(_json(build(agent.body[:middle]))):
            low = middle
        else:
            high = middle - 1
    return build(agent.body[:low])


def run_agent(
    runtime: Runtime, project: ProjectView, action: str, scope: Scope, name: str, description: str, body: str,
    body_path: str, rules: list[str] | None, rules_given: bool, fallback: str | None, fallback_given: bool,
) -> dict[str, Any]:
    home = runtime.config.home
    root = Path(project.root) if scope == "project" else None
    if action == "list":
        reject_arguments(
            action, name=name, description=description, body=body, body_path=body_path, rules=rules_given,
            fallback=fallback_given,
        )
        issues = [
            {"file": issue.path.as_posix(), "loc": ".".join(str(part) for part in issue.loc[1:]), "msg": issue.msg}
            for issue in load_catalog(home, root).issues if issue.path.parent.name == "agents"
        ]
        return fit_list({"invalid": issues[:MAX_INVALID_SHOWN]}, "agents", agent_entries(home, root))
    require(action, name=name)
    if action in {"get", "delete"}:
        reject_arguments(
            action, description=description, body=body, body_path=body_path, rules=rules_given, fallback=fallback_given
        )
    if action == "get":
        return _get(runtime, home, root, name)
    try:
        if action == "delete":
            delete_agent(home, root, name, _profile_key_references(runtime, project, scope, name))
            return {"deleted": name, "scope": scope}
        text = _body_text(body, body_path)
        return _write(runtime, project, scope, action, name, description, text, rules, rules_given, fallback, fallback_given)
    except AgentFileError as exc:
        raise _error(exc) from exc


def _write(
    runtime: Runtime, project: ProjectView, scope: Scope, action: str, name: str, description: str,
    text: str | None, rules: list[str] | None, rules_given: bool, fallback: str | None, fallback_given: bool,
) -> dict[str, Any]:
    home = runtime.config.home
    root = Path(project.root) if scope == "project" else None
    if action == "add":
        require(action, description=description, body=text)
        write_agent(home, root, name=name, description=description, body=text or "", rules=rules, fallback=fallback, create=True)
    else:
        current = current_agent(home, root, name)
        if current is None:
            if not (agents_directory(home, root) / f"{name}.md").is_file():
                raise fail("not_found", f"Agent {name!r} has no file in this scope.", "Call agent with action=list.")
            require(action, description=description, body=text)
        write_agent(
            home, root, name=name,
            description=description or (current.description if current else ""),
            body=text if text is not None else (current.body if current else ""),
            rules=rules if rules_given or current is None else (list(current.rules) if current.rules is not None else None),
            fallback=fallback if fallback_given or current is None else current.fallback,
            create=False,
        )
    agent = load_catalog(home, root).agents[name]
    return {"agent": agent_entry(agent), "references": _profile_key_references(runtime, project, scope, name)}
