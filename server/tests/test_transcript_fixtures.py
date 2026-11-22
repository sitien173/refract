"""Golden transcript: library events through the real mapping and recording path match the committed fixture."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
from coding_agent_cli import Outcome, Result, Usage, events

import refract.runner.drivers as drivers_module
import refract.runner.invocation as invocation
from refract.runtime import Runtime
from tests.orchestration_helpers import config, register_project, repository

FIXTURE = Path(__file__).parents[1] / "web" / "src" / "transcript" / "fixtures" / "recorded.jsonl"
SECRET = "sk-ant-api03-" + "A" * 40


def _library_events() -> list[object]:
    return [
        events.MessageStarted(entity_id="msg-1"),
        *(events.ReasoningDelta(text=f"step {i}. ", entity_id="msg-1") for i in range(12)),
        events.ReasoningDelta(text=f"the key is {SECRET} ", entity_id="msg-1"),
        events.ReasoningDelta(text="then run it.", entity_id="msg-1"),
        events.TextDelta(text="Reading ", entity_id="msg-1"),
        events.TextDelta(text="the file.", entity_id="msg-1"),
        events.MessageCompleted(entity_id="msg-1"),
        events.ToolStarted(tool="Read", activity="tool_call", input={"path": "src/app.py"}, entity_id="tool-1"),
        events.ToolCompleted(tool="Read", status="completed", output="print('hi')\n", entity_id="tool-1"),
        events.ToolStarted(tool="Cat", activity="command", input={"path": "big.log", "password": "hunter2"}, entity_id="tool-2"),
        events.ToolCompleted(tool="Cat", status="completed", output="0123456789" * 2500, entity_id="tool-2"),
        events.ToolStarted(tool="Bash", activity="command", input={"command": ["echo", {"env": f"token={SECRET}"}]}),
        events.ToolCompleted(tool="Bash", status="error", output={"stderr": f"denied {SECRET}", "code": 1}),
        events.FileChanged(path="src/app.py", change="modified", evidence="reported", entity_id="file-1"),
        events.Notice(code="error", message="rate limited, retrying"),
        events.Notice(code="info", message="resumed"),
        events.UsageUpdated(usage=Usage(input=120, output=45, context_used=165, context_window=200_000)),
    ]


@pytest.mark.asyncio
async def test_recorded_transcript_matches_the_golden_fixture(tmp_path: Path, monkeypatch) -> None:
    async def fake_run(request, *, on_event=None, **kwargs):
        for event in _library_events():
            await on_event(event)
        return Result(outcome=Outcome.SUCCESS, text="done", cost_usd=0.0123, num_turns=3)

    ticks = iter(range(10_000))
    monkeypatch.setattr(invocation, "_monotonic", lambda: next(ticks) * 0.25)

    async def supports_streaming(self, target, cancel_event=None):
        return True

    monkeypatch.setattr(drivers_module.coding_agent_cli, "run", fake_run)
    monkeypatch.setattr(drivers_module.DriverRegistry, "available", staticmethod(lambda target: True))
    monkeypatch.setattr(drivers_module.DriverRegistry, "supports_structured_streaming", supports_streaming)
    runtime = Runtime(config(tmp_path / "home"))
    runtime.drivers = drivers_module.DriverRegistry()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        submission = await runtime.submit(project.id, "implement", "test")
        assert (await runtime.wait(submission.job_id, 5)).state == "succeeded"
        lines = runtime.database.stream_path(submission.job_id).read_text(encoding="utf-8").splitlines()
    finally:
        await runtime.close()

    stored = [json.loads(line) for line in lines]
    assert all(type(row["ts"]) is int for row in stored)
    recorded = [json.loads(line) for line in FIXTURE.read_text(encoding="utf-8").splitlines()]
    assert all(type(row["ts"]) is int for row in recorded)
    assert [{k: v for k, v in row.items() if k != "ts"} for row in stored] == [
        {k: v for k, v in row.items() if k != "ts"} for row in recorded
    ]
    assert any(row["data"].get("truncated") for row in recorded)
    assert SECRET not in FIXTURE.read_text(encoding="utf-8")
