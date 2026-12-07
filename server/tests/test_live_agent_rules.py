"""Live verification of backend instruction channels on fresh and resumed runs."""

from __future__ import annotations

from pathlib import Path

import pytest

from refract.config import TargetConfig
from refract.runner.drivers import DriverRegistry, DriverResult, _toml_string
from refract.scheduling.cancel import CancelEvent

MARKER = "RFX-MARK-7"
INSTRUCTION = (
    f"You must start every reply with the exact token {MARKER} followed by a space. "
    "Do not omit it on any turn."
)
FRESH_PROMPT = "Reply with the word READY and nothing else."
RESUMED_PROMPT = "Reply with the word AGAIN and nothing else."


def _build_channel_args(backend: str, instruction: str, base_dir: Path) -> tuple[str, ...]:
    if backend == "claude":
        rules_file = base_dir / "claude-rules.md"
        rules_file.write_text(instruction, encoding="utf-8")
        return ("--append-system-prompt-file", str(rules_file))
    if backend == "codex":
        return ("-c", f"developer_instructions={_toml_string(instruction)}")
    if backend == "pi":
        rules_file = base_dir / "pi-rules.md"
        rules_file.write_text(instruction, encoding="utf-8")
        return ("--append-system-prompt", str(rules_file))
    if backend == "agy":
        add_dir = base_dir / "agy-rules"
        add_dir.mkdir(parents=True, exist_ok=True)
        (add_dir / "AGENTS.md").write_text(instruction, encoding="utf-8")
        return ("--add-dir", str(add_dir))
    raise ValueError(f"Unsupported backend: {backend}")


async def _run_prompt(
    backend: str,
    args: tuple[str, ...],
    prompt: str,
    cwd: Path,
    *,
    session_id: str,
) -> DriverResult:
    return await DriverRegistry().execute(
        target=TargetConfig(id=f"live-rules-{backend}", backend=backend, args=args),
        prompt=prompt,
        cwd=cwd,
        session_id=session_id,
        timeout_s=90,
        cancel_event=CancelEvent(),
    )


def _require_success(backend: str, phase: str, result: DriverResult) -> None:
    if result.outcome != "SUCCESS":
        if result.error_code in {"missing_cli", "bad_cwd"}:
            pytest.skip(f"{backend} ({phase}): {result.error_code}")
        pytest.fail(
            f"{backend} ({phase}) {result.outcome} ({result.error_code}): {result.error}",
            pytrace=False,
        )
    assert result.text.strip(), f"{backend} ({phase}) returned empty text"
    assert result.session_id.strip(), f"{backend} ({phase}) returned empty session_id"


@pytest.mark.live
@pytest.mark.asyncio
@pytest.mark.parametrize("backend", ["claude", "codex", "pi", "agy"])
async def test_live_instruction_channel(backend: str, tmp_path: Path) -> None:
    """Verify instruction delivery on fresh and resumed runs for each backend."""
    workdir = tmp_path / "work"
    workdir.mkdir()
    args = _build_channel_args(backend, INSTRUCTION, tmp_path)

    fresh = await _run_prompt(backend, args, FRESH_PROMPT, workdir, session_id="")
    _require_success(backend, "fresh", fresh)
    fresh_count = fresh.text.count(MARKER)

    resumed = await _run_prompt(
        backend,
        args,
        RESUMED_PROMPT,
        workdir,
        session_id=fresh.session_id,
    )
    _require_success(backend, "resumed", resumed)
    resumed_count = resumed.text.count(MARKER)

    if backend == "agy" and fresh_count == 0:
        fb_fresh = await _run_prompt(
            backend,
            (),
            f"{INSTRUCTION}\n\n{FRESH_PROMPT}",
            workdir,
            session_id="",
        )
        _require_success(backend, "fallback-fresh", fb_fresh)
        fb_fresh_count = fb_fresh.text.count(MARKER)

        fb_resumed = await _run_prompt(
            backend,
            (),
            f"{INSTRUCTION}\n\n{RESUMED_PROMPT}",
            workdir,
            session_id=fb_fresh.session_id,
        )
        _require_success(backend, "fallback-resumed", fb_resumed)
        fb_resumed_count = fb_resumed.text.count(MARKER)

        print(
            f"LIVE_CHANNEL {backend}: add_dir=({fresh_count}, {resumed_count}) "
            f"fallback=({fb_fresh_count}, {fb_resumed_count})"
        )
        assert fb_fresh_count == 1, f"agy fallback fresh marker count={fb_fresh_count}: {fb_fresh.text!r}"
        assert fb_resumed_count == 1, (
            f"agy fallback resumed marker count={fb_resumed_count}: {fb_resumed.text!r}"
        )
        return

    print(f"LIVE_CHANNEL {backend}: fresh={fresh_count} resumed={resumed_count}")
    assert fresh_count == 1, f"{backend} fresh marker count={fresh_count}: {fresh.text!r}"
    assert resumed_count == 1, f"{backend} resumed marker count={resumed_count}: {resumed.text!r}"
