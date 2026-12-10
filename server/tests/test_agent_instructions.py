"""Instruction text reaches each backend through the channel Refract owns."""

from __future__ import annotations

import asyncio
from pathlib import Path

import coding_agent_cli
import pytest

from refract.config import TargetConfig
from refract.runner import drivers
from refract.runner.drivers import (
    CODEX_INSTRUCTION_MAX_CHARS,
    DriverRegistry,
    DriverResult,
    InstructionTooLongError,
    _toml_string,
    instruction_args,
)
from refract.runner.instructions import (
    STEPS_INSTRUCTION,
    agy_session_dir,
    remove_run_dir,
)
from refract.scheduling.cancel import CancelEvent

TEXT = "Agent body.\n\n## Rule: testing\n\nRun the tests. Use \"quotes\" and ünïcode."


@pytest.mark.parametrize(
    ("backend", "flag", "relative"),
    [("claude", "--append-system-prompt-file", "instructions.md"), ("pi", "--append-system-prompt", "instructions.md"),
     ("agy", "--add-dir", "agy/AGENTS.md")],
)
def test_file_channels_write_the_text_under_the_run_dir(tmp_path: Path, backend: str, flag: str, relative: str) -> None:
    run_dir = tmp_path / "runs" / "job" / "1"
    args = instruction_args(backend, TEXT, run_dir)
    assert args[0] == flag
    assert (run_dir / relative).read_text(encoding="utf-8") == TEXT
    assert Path(args[1]) == (run_dir / relative if backend != "agy" else run_dir / "agy")


def test_codex_channel_is_a_quoted_config_override(tmp_path: Path) -> None:
    run_dir = tmp_path / "run"
    assert instruction_args("codex", TEXT, run_dir) == ("-c", f"developer_instructions={_toml_string(TEXT)}")
    assert not run_dir.exists()


def _capture(monkeypatch: pytest.MonkeyPatch) -> list[coding_agent_cli.Request]:
    seen: list[coding_agent_cli.Request] = []

    async def fake_run(request, **_kwargs):
        seen.append(request)
        return coding_agent_cli.Result(outcome=coding_agent_cli.Outcome.SUCCESS, text="ok", session_id="s")

    monkeypatch.setattr(drivers.coding_agent_cli, "run", fake_run)
    return seen


def _execute(target: TargetConfig, tmp_path: Path, session_id: str = "") -> DriverResult:
    return asyncio.run(DriverRegistry().execute(
        target=target, prompt="p", cwd=tmp_path, session_id=session_id, timeout_s=0,
        cancel_event=CancelEvent(), instructions=TEXT, run_dir=tmp_path / "run",
    ))


@pytest.mark.parametrize("backend", ["claude", "codex", "pi", "agy"])
def test_fresh_and_resumed_runs_pass_the_same_instruction_flags(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, backend: str
) -> None:
    seen = _capture(monkeypatch)
    target = TargetConfig(id="t", backend=backend)
    _execute(target, tmp_path)
    _execute(target, tmp_path, session_id="s")
    fresh, resumed = seen
    assert fresh.args == resumed.args
    assert instruction_args(backend, TEXT, tmp_path / "run")[0] in fresh.args


def test_a_target_that_sets_the_owned_flag_is_invalid_args(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    seen = _capture(monkeypatch)
    result = _execute(TargetConfig(id="t", backend="claude", args=("--append-system-prompt-file", "x")), tmp_path)
    assert (result.outcome, result.error_code) == ("TARGET_FATAL", "invalid_args")
    codex = _execute(TargetConfig(id="c", backend="codex", args=("-c", "developer_instructions='x'")), tmp_path)
    assert (codex.outcome, codex.error_code) == ("TARGET_FATAL", "invalid_args")
    assert seen == []


def test_no_instruction_text_adds_no_flag(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    seen = _capture(monkeypatch)
    asyncio.run(DriverRegistry().execute(
        target=TargetConfig(id="t", backend="claude"), prompt="p", cwd=tmp_path, session_id="", timeout_s=0,
        cancel_event=CancelEvent(),
    ))
    assert "--append-system-prompt-file" not in seen[0].args


def test_remove_run_dir_removes_the_attempt_and_empty_job_folder(tmp_path: Path) -> None:
    run_dir = tmp_path / "runs" / "job" / "1"
    instruction_args("claude", TEXT, run_dir)
    remove_run_dir(run_dir)
    assert not (tmp_path / "runs" / "job").exists()
    assert (tmp_path / "runs").is_dir()


def test_remove_run_dir_keeps_an_agy_session_folder(tmp_path: Path) -> None:
    run_dir = agy_session_dir(tmp_path, "project", "session", "agent", "target")
    instruction_args("agy", TEXT, run_dir)
    remove_run_dir(run_dir)
    assert (run_dir / "agy" / "AGENTS.md").is_file()


def test_codex_instruction_text_too_long_for_the_command_line_is_request_fatal(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    seen = _capture(monkeypatch)
    text = "\\" * 20_000  # 20,000 bytes that TOML escaping doubles
    with pytest.raises(InstructionTooLongError):
        instruction_args("codex", text, tmp_path / "run")
    result = asyncio.run(DriverRegistry().execute(
        target=TargetConfig(id="c", backend="codex"), prompt="p", cwd=tmp_path, session_id="", timeout_s=0,
        cancel_event=CancelEvent(), instructions=text, run_dir=tmp_path / "run",
    ))
    assert (result.outcome, result.error_code) == ("REQUEST_FATAL", "agent_invalid")
    assert str(CODEX_INSTRUCTION_MAX_CHARS) in result.error
    assert seen == []


def test_steps_instruction_meets_size_and_content_contract() -> None:
    encoded = STEPS_INSTRUCTION.encode("utf-8")
    assert 0 < len(encoded) < 1_000
    assert '{"steps":[{"title":"...","status":"..."}]}' in STEPS_INSTRUCTION
    assert "UTF-8 JSON" in STEPS_INSTRUCTION
    assert "refract update-steps" in STEPS_INSTRUCTION
    assert "shell command" in STEPS_INSTRUCTION
    assert "built-in" in STEPS_INSTRUCTION
    assert "Do not call a built-in step, plan, or task tool" in STEPS_INSTRUCTION
    for status in ("pending", "in_progress", "done", "skipped", "failed"):
        assert status in STEPS_INSTRUCTION
    assert "start" in STEPS_INSTRUCTION
    assert "step change" in STEPS_INSTRUCTION
    assert "final reply" in STEPS_INSTRUCTION
    assert "never stops the work" in STEPS_INSTRUCTION
    assert "token values" in STEPS_INSTRUCTION
    assert "http://" not in STEPS_INSTRUCTION
    assert "REFRACT_ASK_TOKEN" not in STEPS_INSTRUCTION
