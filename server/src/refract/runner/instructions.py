"""Agent instruction text for one attempt and the run folder that carries it."""

from __future__ import annotations

import shutil
from collections.abc import Mapping
from pathlib import Path

from refract.agents import (
    MAX_RENDERED_BYTES,
    AgentDefinition,
    AgentRenderError,
    RuleDefinition,
    load_catalog,
    render_agent,
)
from refract.models import LEGACY_AGENT_NAMES
from refract.runner.drivers import DriverResult

_STEPS_MARKER = "refract update-steps"

STEPS_INSTRUCTION = (
    "## Progress steps\n"
    "\n"
    'Report live step progress by piping `{"steps":[{"title":"...","status":"..."}]}` as UTF-8 JSON '
    "to `refract update-steps`.\n"
    "Send the full ordered list of 1 to 12 short step titles at the start, on each step change, "
    "and with all steps `done` before the final reply.\n"
    "Valid statuses are `pending`, `in_progress`, `done`, `skipped`, and `failed`.\n"
    "A failed call never stops the work.\n"
    "Keep the ask URL and token values out of all output."
)


def render_agent_instructions(
    agent: AgentDefinition,
    rules: Mapping[str, RuleDefinition],
    *,
    progress_steps: bool = False,
) -> str:
    """Render an agent and its rules, optionally appending the progress-steps instruction."""
    rendered = render_agent(agent, rules)
    if not progress_steps or _STEPS_MARKER in rendered:
        return rendered
    combined = f"{rendered}\n\n{STEPS_INSTRUCTION}" if rendered else STEPS_INSTRUCTION
    encoded_size = len(combined.encode("utf-8"))
    if encoded_size > MAX_RENDERED_BYTES:
        raise AgentRenderError(
            "config_invalid",
            (
                f"Agent '{agent.name}' rendered instructions are {encoded_size} UTF-8 bytes, "
                f"exceeding the {MAX_RENDERED_BYTES}-byte limit."
            ),
        )
    return combined


def agent_instructions(
    home: Path,
    project_root: Path,
    agent_name: str,
    *,
    progress_steps: bool = False,
) -> str | DriverResult:
    """Render the agent and its rules at attempt start, or return a request-fatal result that names the file."""
    catalog = load_catalog(home, project_root)
    name = LEGACY_AGENT_NAMES.get(agent_name, agent_name)
    agent = catalog.agents.get(name)
    if agent is None:
        issue = next(
            (item for item in catalog.issues if item.path.parent.name == "agents" and item.path.stem == name), None
        )
        message = (
            f"Agent file is invalid: {issue.path.as_posix()}: {issue.msg}" if issue is not None
            else f"Agent {name!r} has no file in agents/"
        )
        return DriverResult("REQUEST_FATAL", "", "", message, "agent_invalid")
    try:
        return render_agent_instructions(agent, catalog.rules, progress_steps=progress_steps)
    except AgentRenderError as exc:
        return DriverResult("REQUEST_FATAL", "", "", f"{exc} file={agent.path.as_posix()}", "agent_invalid")


def remove_run_dir(run_dir: Path) -> None:
    """Delete one attempt's run folder, then its job folder when empty. A file held open on Windows stays."""
    shutil.rmtree(run_dir, ignore_errors=True)
    try:
        run_dir.parent.rmdir()
    except OSError:
        pass
