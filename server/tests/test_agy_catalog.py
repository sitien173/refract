"""Tests for agy catalog parsing, level stripping, variant resolution, and caching."""

from __future__ import annotations

import json
import shutil
import subprocess
from collections.abc import Iterator
from pathlib import Path
from types import SimpleNamespace
from typing import Self

import pytest

from refract.models import OrchestrationError
from refract.runner import agy_catalog
from refract.runner.agy_catalog import (
    CATALOG_TTL_S,
    AgyCatalogCache,
    AgyCatalogError,
    VariantResolution,
    base_model_name,
    clear_cache,
    clear_cache_on_error,
    get_cached_catalog,
    load_catalog,
    parse_catalog,
    reset_cache,
    resolve_variant,
    split_model_level,
)
from tests.cli_stub import stub_cli

RECORDED_AGY_MODELS_LINES = (
    "Fetching available models...",
    "gemini-4-neon-high\tGemini 4 Neon (High)",
    "gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)",
    "gemini-4-neon-medium\tGemini 4 Neon (Medium)",
    "gemini-4-neon-low\tGemini 4 Neon (Low)",
    "gemini-4-carbon-medium\tGemini 4 Carbon (Medium)",
    "gemini-4-carbon-high\tGemini 4 Carbon (High)",
    "gemini-4-carbon-low\tGemini 4 Carbon (Low)",
    "gemini-4-argon-high\tGemini 4 Argon (High)",
    "gemini-4-argon-medium\tGemini 4 Argon (Medium)",
    "gemini-pro-orchestrator-neon\tOrchestrator (Neon)",
    "gemini-pro-orchestrator\tOrchestrator (Carbon)",
    "claude-opus-5-5-low\tClaude Opus 5.5 (Low)",
    "claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)",
    "claude-opus-5-5-high\tClaude Opus 5.5 (High)",
    "claude-opus-4-6-thinking\tClaude Opus 4.6 (Thinking)",
)

RECORDED_AGY_MODELS_LF = "\n".join(RECORDED_AGY_MODELS_LINES)
RECORDED_AGY_MODELS_CRLF = RECORDED_AGY_MODELS_LF.replace("\n", "\r\n") + "\r\n"


@pytest.fixture(autouse=True)
def _reset_default_agy_cache() -> Iterator[None]:
    reset_cache()
    try:
        yield
    finally:
        reset_cache()


def test_parse_catalog_accepts_crlf_and_skips_progress_and_non_tab_lines() -> None:
    text = "Fetching available models...\r\n\r\n" + RECORDED_AGY_MODELS_CRLF + "Done.\r\n"
    entries = parse_catalog(text)

    assert len(entries) == 15
    assert entries[0] == ("gemini-4-neon-high", "Gemini 4 Neon (High)")
    assert entries[6] == ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)")
    assert ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)") in entries
    assert ("claude-opus-4-6-thinking", "Claude Opus 4.6 (Thinking)") in entries
    assert all("\r" not in model_id and "\r" not in display for model_id, display in entries)


@pytest.mark.parametrize(
    ("model", "expected_base", "expected_level"),
    [
        ("Gemini 4 Neon (Low)", "Gemini 4 Neon", "low"),
        ("Gemini 4 Neon (Medium)", "Gemini 4 Neon", "medium"),
        ("Gemini 4 Neon (High)", "Gemini 4 Neon", "high"),
        ("Gemini 4 Neon (XHigh)", "Gemini 4 Neon", "xhigh"),
        ("gemini-4-neon-low", "gemini-4-neon", "low"),
        ("gemini-4-neon-medium", "gemini-4-neon", "medium"),
        ("gemini-4-neon-high", "gemini-4-neon", "high"),
        ("gemini-4-neon-xhigh", "gemini-4-neon", "xhigh"),
        ("Orchestrator (Neon)", "Orchestrator (Neon)", ""),
        ("Orchestrator (Carbon)", "Orchestrator (Carbon)", ""),
        ("Claude Opus 4.6 (Thinking)", "Claude Opus 4.6 (Thinking)", ""),
        ("gemini-pro-orchestrator-neon", "gemini-pro-orchestrator-neon", ""),
        ("Gemini 4 Carbon", "Gemini 4 Carbon", ""),
        ("gemini-4-carbon", "gemini-4-carbon", ""),
        ("Gemini 4 Carbon (high)", "Gemini 4 Carbon (high)", ""),
        ("-low", "-low", ""),
        (" (Low)", " (Low)", ""),
        ("", "", ""),
    ],
    ids=[
        "display-low",
        "display-medium",
        "display-high",
        "display-xhigh",
        "id-low",
        "id-medium",
        "id-high",
        "id-xhigh",
        "non-level-orchestrator-neon",
        "non-level-orchestrator-carbon",
        "non-level-claude-thinking",
        "non-level-id-neon",
        "base-display",
        "base-id",
        "wrong-case-display-paren",
        "bare-id-suffix",
        "bare-display-suffix",
        "empty",
    ],
)
def test_split_model_level_and_base_model_name(
    model: str, expected_base: str, expected_level: str
) -> None:
    assert split_model_level(model) == (expected_base, expected_level)
    assert base_model_name(model) == expected_base


@pytest.mark.parametrize(
    ("target_model", "level", "expected_variant", "expected_levels"),
    [
        ("Gemini 4 Carbon", "low", "Gemini 4 Carbon (Low)", ("low", "medium", "high")),
        ("Gemini 4 Argon (High)", "medium", "Gemini 4 Argon (Medium)", ("medium", "high")),
        ("gemini-4-carbon", "low", "gemini-4-carbon-low", ("low", "medium", "high")),
        ("gemini-4-carbon-high", "medium", "gemini-4-carbon-medium", ("low", "medium", "high")),
        ("Gemini 4 Neon", "xhigh", "Gemini 4 Neon (XHigh)", ("low", "medium", "high", "xhigh")),
        ("gemini-4-neon-low", "xhigh", "gemini-4-neon-xhigh", ("low", "medium", "high", "xhigh")),
        ("Claude Opus 5.5", "high", "Claude Opus 5.5 (High)", ("low", "medium", "high")),
        ("claude-opus-5-5-low", "medium", "claude-opus-5-5-medium", ("low", "medium", "high")),
    ],
    ids=[
        "base-display-to-display",
        "level-display-to-display",
        "base-id-to-id",
        "level-id-to-id",
        "base-display-xhigh",
        "level-id-xhigh",
        "claude-base-display",
        "claude-level-id",
    ],
)
def test_resolve_variant_preserves_all_four_name_forms(
    target_model: str,
    level: str,
    expected_variant: str,
    expected_levels: tuple[str, ...],
) -> None:
    entries = parse_catalog(RECORDED_AGY_MODELS_CRLF)
    result = resolve_variant(entries, target_model, level)
    assert result == VariantResolution(variant=expected_variant, available_levels=expected_levels)


@pytest.mark.parametrize(
    ("target_model", "level", "expected_levels"),
    [
        ("Gemini 4 Carbon", "xhigh", ("low", "medium", "high")),
        ("Gemini 4 Carbon (High)", "xhigh", ("low", "medium", "high")),
        ("gemini-4-carbon", "xhigh", ("low", "medium", "high")),
        ("gemini-4-carbon-high", "xhigh", ("low", "medium", "high")),
        ("Gemini 4 Argon (High)", "low", ("medium", "high")),
        ("Orchestrator (Neon)", "high", ()),
        ("gemini-pro-orchestrator-neon", "high", ()),
        ("Claude Opus 4.6 (Thinking)", "medium", ()),
        ("claude-opus-4-6-thinking", "medium", ()),
        ("Unknown Model", "low", ()),
    ],
    ids=[
        "carbon-display-missing-xhigh",
        "carbon-level-display-missing-xhigh",
        "carbon-base-id-missing-xhigh",
        "carbon-level-id-missing-xhigh",
        "argon-missing-low",
        "orchestrator-display-no-levels",
        "orchestrator-id-no-levels",
        "claude-thinking-display-no-levels",
        "claude-thinking-id-no-levels",
        "unknown-model",
    ],
)
def test_resolve_variant_returns_available_levels_when_missing(
    target_model: str, level: str, expected_levels: tuple[str, ...]
) -> None:
    entries = parse_catalog(RECORDED_AGY_MODELS_CRLF)
    result = resolve_variant(entries, target_model, level)
    assert result == VariantResolution(variant=None, available_levels=expected_levels)


def test_catalog_cache_reuses_entries_for_one_hour_and_refreshes_after_ttl() -> None:
    now = 100.0
    calls = 0

    def runner(_timeout_s: float) -> str:
        nonlocal calls
        calls += 1
        return RECORDED_AGY_MODELS_CRLF

    cache = AgyCatalogCache(clock=lambda: now, runner=runner)
    assert cache.get_cached() is None

    first = cache.load()
    assert calls == 1
    assert cache.get_cached() == first

    now += CATALOG_TTL_S - 0.1
    assert cache.get_cached() == first
    assert cache.load() == first
    assert calls == 1

    now += 0.1
    assert cache.get_cached() is None
    second = cache.load()
    assert calls == 2
    assert second == first


def test_catalog_cache_clear_and_error_clearing_rules() -> None:
    calls = 0

    def runner(_timeout_s: float) -> str:
        nonlocal calls
        calls += 1
        return RECORDED_AGY_MODELS_CRLF

    reset_cache(clock=lambda: 10.0, runner=runner)
    loaded = load_catalog()
    assert calls == 1
    assert get_cached_catalog() == loaded

    assert not clear_cache_on_error("claude", "TARGET_FATAL", "invalid model selection")
    assert not clear_cache_on_error("agy", "SUCCESS", "invalid model selection")
    assert not clear_cache_on_error("agy", "RETRYABLE", "rate limit")
    assert get_cached_catalog() == loaded

    assert clear_cache_on_error(
        "agy",
        "TARGET_FATAL",
        "invalid model selection (foo): --model foo conflicts with --effort=low",
    )
    assert get_cached_catalog() is None

    load_catalog()
    assert calls == 2
    clear_cache()
    assert get_cached_catalog() is None


def test_catalog_clear_during_in_flight_load_does_not_cache_stale_entries() -> None:
    cache: AgyCatalogCache

    def runner(_timeout_s: float) -> str:
        cache.clear()
        return RECORDED_AGY_MODELS_CRLF

    cache = AgyCatalogCache(clock=lambda: 1.0, runner=runner)
    loaded = cache.load()
    assert len(loaded.entries) == 15
    assert cache.get_cached() is None


def test_catalog_load_fails_on_zero_parsed_lines() -> None:
    cache = AgyCatalogCache(runner=lambda _timeout_s: "Fetching available models...\r\n\r\n")
    with pytest.raises(AgyCatalogError, match="no model"):
        cache.load()
    assert cache.get_cached() is None


def test_catalog_runs_fake_agy_models_with_crlf_and_caches(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    count_file = tmp_path / "models-count.txt"
    stub_cli(
        monkeypatch,
        tmp_path,
        "agy",
        models_lines=RECORDED_AGY_MODELS_LINES,
        models_crlf=True,
        models_count_file=count_file,
    )

    first = load_catalog()
    second = load_catalog()

    assert first == second
    assert len(first.entries) == 15
    assert first.resolve("Gemini 4 Argon (High)", "medium").variant == "Gemini 4 Argon (Medium)"
    assert first.resolve("gemini-4-carbon", "low").variant == "gemini-4-carbon-low"
    assert count_file.read_text(encoding="utf-8") == "1"


def test_catalog_fails_when_agy_missing_on_path(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(shutil, "which", lambda *_args, **_kwargs: None)
    with pytest.raises(AgyCatalogError, match="PATH"):
        load_catalog()


def test_catalog_fails_on_nonzero_exit_code(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    stub_cli(
        monkeypatch,
        tmp_path,
        "agy",
        models_exit_code=2,
        models_stderr_lines=["auth token expired"],
    )
    with pytest.raises(AgyCatalogError, match=r"code 2.*auth token expired"):
        load_catalog()


def test_catalog_fails_on_timeout(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    stub_cli(
        monkeypatch,
        tmp_path,
        "agy",
        models_lines=RECORDED_AGY_MODELS_LINES,
        models_sleep_s=5.0,
    )
    cache = AgyCatalogCache(timeout_s=0.1)
    with pytest.raises(AgyCatalogError, match="timed out"):
        cache.load()


def test_catalog_uses_shutil_which_prepare_command_and_shell_false(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: dict[str, object] = {}

    class FakeProcess:
        pid = 99999
        returncode = 0

        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        def communicate(self, timeout: float | None = None) -> tuple[bytes, bytes]:
            seen["timeout"] = timeout
            return RECORDED_AGY_MODELS_CRLF.encode("utf-8"), b""

    def fake_prepare(command: list[str]) -> list[str]:
        seen["prepare_in"] = list(command)
        return ["pwsh", "-File", "C:\\bin\\agy.ps1", *command[1:]]

    def fake_popen(argv: list[str], **kwargs: object) -> FakeProcess:
        seen["popen_argv"] = list(argv)
        seen["shell"] = kwargs.get("shell")
        return FakeProcess()

    monkeypatch.setattr(shutil, "which", lambda name, *_a, **_k: "C:\\bin\\agy.cmd" if name == "agy" else None)
    monkeypatch.setattr(agy_catalog, "prepare_command", fake_prepare)
    monkeypatch.setattr(agy_catalog.subprocess, "Popen", fake_popen)

    catalog = load_catalog()
    assert len(catalog.entries) == 15
    assert seen["prepare_in"] == ["C:\\bin\\agy.cmd", "models"]
    assert seen["popen_argv"] == ["pwsh", "-File", "C:\\bin\\agy.ps1", "models"]
    assert seen["shell"] is False
    assert seen["timeout"] == agy_catalog.CATALOG_TIMEOUT_S


def test_run_agy_command_returns_none_when_agy_missing_on_path(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(shutil, "which", lambda *_args, **_kwargs: None)
    assert agy_catalog.run_agy_command(("usage", "--json"), timeout_s=20.0) is None


def test_run_agy_command_passes_args_prepare_command_shell_false_and_devnull(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: dict[str, object] = {}

    class FakeProcess:
        pid = 88888
        returncode = 3

        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        def communicate(self, timeout: float | None = None) -> tuple[bytes, bytes]:
            seen["timeout"] = timeout
            return b'{"status":"SUCCESS"}', b"warn\n"

    def fake_prepare(command: list[str]) -> list[str]:
        seen["prepare_in"] = list(command)
        return ["pwsh", "-File", "C:\\bin\\agy.ps1", *command[1:]]

    def fake_popen(argv: list[str], **kwargs: object) -> FakeProcess:
        seen["popen_argv"] = list(argv)
        seen["stdin"] = kwargs.get("stdin")
        seen["stdout"] = kwargs.get("stdout")
        seen["stderr"] = kwargs.get("stderr")
        seen["shell"] = kwargs.get("shell")
        return FakeProcess()

    monkeypatch.setattr(
        shutil, "which", lambda name, *_a, **_k: "C:\\bin\\agy.cmd" if name == "agy" else None
    )
    monkeypatch.setattr(agy_catalog, "prepare_command", fake_prepare)
    monkeypatch.setattr(agy_catalog.subprocess, "Popen", fake_popen)

    result = agy_catalog.run_agy_command(("usage", "--json"), timeout_s=20.0)
    assert result == (3, '{"status":"SUCCESS"}', "warn\n")
    assert seen["prepare_in"] == ["C:\\bin\\agy.cmd", "usage", "--json"]
    assert seen["popen_argv"] == ["pwsh", "-File", "C:\\bin\\agy.ps1", "usage", "--json"]
    assert seen["stdin"] == subprocess.DEVNULL
    assert seen["stdout"] == subprocess.PIPE
    assert seen["stderr"] == subprocess.PIPE
    assert seen["shell"] is False
    assert seen["timeout"] == 20.0


def test_run_agy_command_kills_process_tree_and_reraises_on_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    killed_pids: list[int] = []
    communicate_timeouts: list[float | None] = []

    class HangingProcess:
        pid = 77777
        returncode = -9

        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_args: object) -> None:
            return None

        def communicate(self, timeout: float | None = None) -> tuple[bytes, bytes]:
            communicate_timeouts.append(timeout)
            if len(communicate_timeouts) == 1:
                raise subprocess.TimeoutExpired(["agy", "usage", "--json"], 20.0)
            return b"", b""

    monkeypatch.setattr(
        shutil, "which", lambda name, *_a, **_k: "/usr/bin/agy" if name == "agy" else None
    )
    monkeypatch.setattr(agy_catalog, "prepare_command", lambda command: command)
    monkeypatch.setattr(agy_catalog.subprocess, "Popen", lambda *_a, **_k: HangingProcess())
    monkeypatch.setattr(agy_catalog, "kill_process_tree", killed_pids.append)

    with pytest.raises(subprocess.TimeoutExpired):
        agy_catalog.run_agy_command(("usage", "--json"), timeout_s=20.0)
    assert killed_pids == [77777]
    assert communicate_timeouts == [20.0, 5]


def test_run_agy_command_runs_fake_agy_cli_end_to_end(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record_path = tmp_path / "record.json"
    stub_cli(
        monkeypatch,
        tmp_path,
        "agy",
        lines=['{"status":"SUCCESS"}'],
        stderr_lines=["notice"],
        exit_code=0,
        record=record_path,
    )

    # Under 8-worker xdist load on Windows, pwsh.exe + venv Python startup can hit 5.0s
    # (observed Popen returncode=0 right as TimeoutExpired fired).
    result = agy_catalog.run_agy_command(("usage", "--json"), timeout_s=30.0)
    assert result is not None
    returncode, stdout, stderr = result
    assert returncode == 0
    assert stdout.strip() == '{"status":"SUCCESS"}'
    assert stderr.strip() == "notice"

    recorded = json.loads(record_path.read_text(encoding="utf-8"))
    assert recorded["argv"] == ["agy", "usage", "--json"]
    assert recorded["stdin"] == ""



def test_missing_model_error_lists_catalog_models() -> None:
    catalog = agy_catalog.AgyCatalog(parse_catalog("\n".join(RECORDED_AGY_MODELS_LINES)))
    models = agy_catalog.catalog_models(catalog)
    assert models[:2] == ("gemini-4-neon (Gemini 4 Neon)", "gemini-4-carbon (Gemini 4 Carbon)")
    assert len(models) == len(set(models))
    plan = SimpleNamespace(targets=(SimpleNamespace(id="agy/neon", model="Gemini Neon X"),))
    with pytest.raises(OrchestrationError) as raised:
        agy_catalog.drop_missing_targets(plan, frozenset({"agy/neon"}), catalog)  # type: ignore[arg-type]
    assert raised.value.code == "targets_unavailable"
    assert "'agy/neon' model 'Gemini Neon X'" in str(raised.value)
    assert "Catalog models: gemini-4-neon (Gemini 4 Neon), gemini-4-carbon (Gemini 4 Carbon)" in str(raised.value)
    with pytest.raises(OrchestrationError) as without:
        agy_catalog.drop_missing_targets(plan, frozenset({"agy/neon"}))  # type: ignore[arg-type]
    assert "Catalog models" not in str(without.value)
