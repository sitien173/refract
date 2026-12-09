"""Agent instruction text reaches each backend through the channel Refract owns."""

from __future__ import annotations

import asyncio
from pathlib import Path

import coding_agent_cli
import pytest

from refract.agents import MAX_RENDERED_BYTES, load_catalog, seed_starter_files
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
    agent_instructions,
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


def test_agent_instructions_render_a_starter_agent(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    text = agent_instructions(tmp_path, tmp_path / "project", "worker-implement")
    assert isinstance(text, str)
    assert "## Rule: security" in text


def test_a_deleted_agent_fails_the_attempt_request_fatal(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    (tmp_path / "agents" / "adviser.md").unlink()
    result = agent_instructions(tmp_path, tmp_path / "project", "adviser")
    assert isinstance(result, DriverResult)
    assert (result.outcome, result.error_code) == ("REQUEST_FATAL", "agent_invalid")
    assert "adviser" in result.error


def test_an_invalid_agent_file_is_named_in_the_failure(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    path = tmp_path / "agents" / "general.md"
    path.write_text("broken\n", encoding="utf-8")
    result = agent_instructions(tmp_path, tmp_path / "project", "general")
    assert isinstance(result, DriverResult)
    assert path.as_posix() in result.error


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


def _write_agent(home: Path, name: str, body: str, *, rules: str = "[]") -> None:
    agents_dir = home / "agents"
    agents_dir.mkdir(parents=True, exist_ok=True)
    (agents_dir / f"{name}.md").write_text(
        f"---\nname: {name}\ndescription: Test agent.\nrules: {rules}\n---\n{body}\n",
        encoding="utf-8",
    )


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


def test_agent_instructions_appends_steps_instruction_when_progress_steps_is_true(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    base = agent_instructions(tmp_path, tmp_path / "project", "worker-implement")
    with_steps = agent_instructions(tmp_path, tmp_path / "project", "worker-implement", progress_steps=True)
    assert isinstance(base, str)
    assert isinstance(with_steps, str)
    assert "refract update-steps" not in base
    assert with_steps == f"{base}\n\n{STEPS_INSTRUCTION}"

    _write_agent(tmp_path, "empty", "")
    empty_with_steps = agent_instructions(tmp_path, tmp_path / "project", "empty", progress_steps=True)
    assert empty_with_steps == STEPS_INSTRUCTION


def test_agent_instructions_skips_steps_instruction_when_progress_steps_is_false(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    default_text = agent_instructions(tmp_path, tmp_path / "project", "worker-implement")
    explicit_false = agent_instructions(
        tmp_path, tmp_path / "project", "worker-implement", progress_steps=False
    )
    assert isinstance(explicit_false, str)
    assert explicit_false == default_text
    assert "refract update-steps" not in explicit_false


def test_agent_instructions_skips_steps_instruction_when_text_mentions_command(tmp_path: Path) -> None:
    _write_agent(tmp_path, "custom", "Report progress with refract update-steps.")
    text = agent_instructions(tmp_path, tmp_path / "project", "custom", progress_steps=True)
    assert text == "Report progress with refract update-steps."

    rules_dir = tmp_path / "rules"
    rules_dir.mkdir(parents=True, exist_ok=True)
    (rules_dir / "progress.md").write_text("Pipe JSON to refract update-steps.\n", encoding="utf-8")
    _write_agent(tmp_path, "ruled", "Agent body.", rules="[progress]")
    ruled_text = agent_instructions(tmp_path, tmp_path / "project", "ruled", progress_steps=True)
    assert ruled_text == "Agent body.\n\n## Rule: progress\n\nPipe JSON to refract update-steps."


def test_agent_instructions_does_not_skip_for_other_update_steps_forms(tmp_path: Path) -> None:
    body = "Call update-steps or POST /steps when ready."
    _write_agent(tmp_path, "partial", body)
    text = agent_instructions(tmp_path, tmp_path / "project", "partial", progress_steps=True)
    assert isinstance(text, str)
    assert "refract update-steps" in text
    assert text == f"{body}\n\n{STEPS_INSTRUCTION}"


def test_largest_starter_agent_with_steps_fits_codex_limit(tmp_path: Path) -> None:
    seed_starter_files(tmp_path)
    catalog = load_catalog(tmp_path)
    rendered = [
        agent_instructions(tmp_path, tmp_path / "project", name, progress_steps=True)
        for name in sorted(catalog.agents)
    ]
    texts = [item for item in rendered if isinstance(item, str)]
    assert len(texts) == len(catalog.agents)
    largest = max(texts, key=len)
    assert "refract update-steps" in largest
    assert STEPS_INSTRUCTION in largest
    args = instruction_args("codex", largest, tmp_path / "run")
    assert args[0] == "-c"
    assert len(args[1]) < CODEX_INSTRUCTION_MAX_CHARS


def test_agent_instructions_rejects_text_that_exceeds_limit_with_steps(tmp_path: Path) -> None:
    body = "a" * (MAX_RENDERED_BYTES - 10)
    _write_agent(tmp_path, "near-limit", body)
    without_steps = agent_instructions(tmp_path, tmp_path / "project", "near-limit", progress_steps=False)
    assert without_steps == body
    with_steps = agent_instructions(tmp_path, tmp_path / "project", "near-limit", progress_steps=True)
    assert isinstance(with_steps, DriverResult)
    assert (with_steps.outcome, with_steps.error_code) == ("REQUEST_FATAL", "agent_invalid")
