"""Agent instruction text for one attempt and the run folder that carries it."""

from __future__ import annotations

import shutil
from pathlib import Path

from refract.agents import AgentRenderError, load_catalog, render_agent
from refract.models import LEGACY_AGENT_NAMES
from refract.runner.drivers import DriverResult


def agent_instructions(home: Path, project_root: Path, agent_name: str) -> str | DriverResult:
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
        return render_agent(agent, catalog.rules)
    except AgentRenderError as exc:
        return DriverResult("REQUEST_FATAL", "", "", f"{exc} file={agent.path.as_posix()}", "agent_invalid")


def remove_run_dir(run_dir: Path) -> None:
    """Delete one attempt's run folder, then its job folder when empty. A file held open on Windows stays."""
    shutil.rmtree(run_dir, ignore_errors=True)
    try:
        run_dir.parent.rmdir()
    except OSError:
        pass
