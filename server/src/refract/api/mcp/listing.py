"""Catalog data that `list` returns: agents with their fallback, and profile issues."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from refract.agents import AgentDefinition, load_catalog
from refract.api.mcp.responses import _fits_response, _json
from refract.config import DaemonConfig
from refract.store.attempts import parse_steps


def agent_entry(agent: AgentDefinition) -> dict[str, Any]:
    return {
        "name": agent.name, "description": agent.description, "source": agent.source,
        "rules": list(agent.rules) if agent.rules is not None else None, "fallback": agent.fallback,
    }


def agent_entries(home: Path, project_root: Path | None) -> list[dict[str, Any]]:
    """Valid agents for the scope; invalid files are left out and reported by refract doctor."""
    agents = load_catalog(home, project_root).agents
    return [agent_entry(agent) for agent in sorted(agents.values(), key=lambda item: item.name)]


def steps_summary(raw: str | None) -> dict[str, Any] | None:
    """Compact progress summary of the latest attempt's steps for an active `list` row."""
    steps = parse_steps(raw)
    if not steps:
        return None
    done = sum(1 for item in steps if item.get("status") == "done")
    current = next(
        (
            item["title"]
            for item in steps
            if item.get("status") == "in_progress" and isinstance(item.get("title"), str)
        ),
        None,
    )
    return {"done": done, "total": len(steps), "current": current}


def profiles_payload(payload: dict[str, Any], catalog: DaemonConfig) -> dict[str, Any]:
    """Add `profiles`, with as many issues as fit under the response limit and a count of the rest."""
    issues = [
        {"profile": profile, "agent": agent, "loc": ".".join(str(part) for part in issue.loc), "msg": issue.msg}
        for (profile, agent), issue in catalog.profile_issues.items()
    ]
    profiles = {"default": catalog.default_profile, "available": sorted(catalog.profiles), "issues": issues}

    def build(count: int) -> dict[str, Any]:
        shown = {**profiles, "issues": issues[:count]}
        if count < len(issues):
            shown["issues_omitted"] = len(issues) - count
        return {**payload, "profiles": shown}

    low, high = 0, len(issues)
    while low < high:
        middle = (low + high + 1) // 2
        if _fits_response(_json(build(middle))):
            low = middle
        else:
            high = middle - 1
    return build(low)
