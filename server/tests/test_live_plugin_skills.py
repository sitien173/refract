"""Live checks that Claude Code loads the expected plugin skill for a request."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

PLUGIN_DIR = Path(__file__).resolve().parents[2] / "plugin"
# Disable the installed copy, so only the skills of this checkout load.
SETTINGS = json.dumps({"enabledPlugins": {"refract@refract": False}})
# Keep built-in tools read-only and stop Refract jobs. The SessionStart hook
# can still start the local daemon, as it does in a normal session.
DISALLOWED_TOOLS = ("Bash", "Edit", "Write", "NotebookEdit", "mcp__plugin_refract_refract__submit")
# A nested session or REFRACT_DISABLE in the caller environment changes the run.
AMBIENT_ENV = ("CLAUDECODE", "REFRACT_DISABLE")
TIMEOUT_S = 600

CASES = [
    ("Let's add a CSV export option to the report command.", "brainstorming"),
    (
        "Write an implementation plan for the confirmed design in docs/plans/csv-export/DESIGN.md.",
        "writing-plans",
    ),
    ("Run the next phase of the plan in docs/plans/csv-export.", "executing-plans"),
]


def _events(stream: str) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    for line in stream.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(event, dict):
            events.append(event)
    return events


def _blocks(
    events: list[dict[str, Any]], event_type: str, block_type: str
) -> Iterator[dict[str, Any]]:
    for event in events:
        if event.get("type") != event_type:
            continue
        content = (event.get("message") or {}).get("content")
        if not isinstance(content, list):
            continue
        for block in content:
            if isinstance(block, dict) and block.get("type") == block_type:
                yield block


def _skill_load(
    events: list[dict[str, Any]], expected: str
) -> tuple[dict[str, Any] | None, list[str]]:
    """Return the result of the expected Skill call and the other tools called before it."""
    skill_id: object = None
    early: list[str] = []
    for event in events:
        for call in _blocks([event], "assistant", "tool_use"):
            name = str(call.get("name", ""))
            if name != "Skill":
                early.append(name)
            elif skill_id is None and (call.get("input") or {}).get("skill") == expected:
                skill_id = call.get("id")
        for result in _blocks([event], "user", "tool_result"):
            if skill_id is not None and result.get("tool_use_id") == skill_id:
                return result, early
    return None, early


@pytest.mark.live
@pytest.mark.parametrize(("prompt", "skill"), CASES, ids=[skill for _, skill in CASES])
def test_live_request_loads_expected_skill_before_other_tools(
    tmp_path: Path, prompt: str, skill: str
) -> None:
    claude = shutil.which("claude")
    if claude is None:
        pytest.skip("claude CLI not found")
    completed = subprocess.run(
        [
            claude,
            "-p",
            prompt,
            "--plugin-dir",
            str(PLUGIN_DIR),
            "--settings",
            SETTINGS,
            "--strict-mcp-config",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "--allowedTools",
            "Skill",
            "--disallowedTools",
            *DISALLOWED_TOOLS,
        ],
        cwd=tmp_path,
        env={
            **{k: v for k, v in os.environ.items() if k not in AMBIENT_ENV},
            "REFRACT_NO_UPDATE_CHECK": "1",
        },
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=TIMEOUT_S,
        check=False,
    )
    detail = f"exit={completed.returncode}; stderr={completed.stderr[-2000:]}"
    assert completed.returncode == 0, detail
    expected = f"refract:{skill}"
    result, early = _skill_load(_events(completed.stdout), expected)
    assert result is not None, f"{expected} not loaded; tools={early}; {detail}"
    assert not result.get("is_error"), f"{expected} failed: {result}"
    assert not early, f"tools ran before {expected} loaded: {early}"
