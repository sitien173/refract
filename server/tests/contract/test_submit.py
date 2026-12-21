"""Contract tests for submit, from_job, and get."""

from __future__ import annotations

import json
import os
import shutil
from pathlib import Path

import pytest

from tests.cli_stub import FAKE_CLI
from tests.contract.conftest import (
    ContractDaemon,
    call_tool_json,
    wait_for_file,
    wait_for_job,
    write_config,
)
from tests.launchers import install_launcher


@pytest.mark.asyncio
@pytest.mark.parametrize("scope", ["global", "project"])
async def test_submit_and_list_report_invalid_config_source(daemon: ContractDaemon, scope: str) -> None:
    config_path = daemon.home / "config.toml" if scope == "global" else daemon.repo / ".refract" / "config.toml"
    config_path.parent.mkdir(parents=True, exist_ok=True)
    if scope == "global":
        with config_path.open("a", encoding="utf-8") as handle:
            handle.write('\n[example]\nsecret = "do-not-expose"\n')
    else:
        config_path.write_text('[example]\nsecret = "do-not-expose"\n', encoding="utf-8")
    async with daemon.mcp_session() as session:
        listed = await call_tool_json(session, "list", {"path": str(daemon.repo)})
        submitted = await call_tool_json(
            session, "submit", {"path": str(daemon.repo), "agent": "advise", "prompt": "test"},
        )
    for result in (listed, submitted):
        assert result["code"] == "config_invalid"
        assert config_path.as_posix() in result["next_action"]
        assert "[example]" in result["message"] or "[example]" in result["next_action"]
        assert "do-not-expose" not in str(result)


@pytest.mark.asyncio
async def test_submit_and_wait_succeeds(daemon: ContractDaemon) -> None:
    """Submitting a job and waiting on it reaches succeeded with output."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "prompt": "Hello contract harness",
            },
        )
        job_id = submitted["job"]["id"]
        assert submitted["job"]["state"] in {"queued", "running"}

        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["id"] == job_id
        assert waited["job"]["state"] == "succeeded"


@pytest.mark.asyncio
async def test_submit_from_job_copies_fields_and_picks_next_target(daemon: ContractDaemon) -> None:
    """submit(from_job) copies agent, profile, session, prompt and picks the next target."""
    async with daemon.mcp_session() as session:
        first = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "profile": "contract",
                "session": "copy-session",
                "prompt": "Initial prompt",
            },
        )
        first_id = first["job"]["id"]
        await call_tool_json(session, "wait", {"job_ids": [first_id], "timeout_s": 15})

        second = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "from_job": first_id},
        )
        second_id = second["job"]["id"]
        waited = await call_tool_json(session, "wait", {"job_ids": [second_id], "timeout_s": 15})
        assert waited["job"]["agent"] == "advise"
        assert waited["job"]["profile"] == "contract"
        assert waited["job"]["session"] == "copy-session"
        assert waited["job"]["target_id"] == "claude-secondary"


@pytest.mark.asyncio
async def test_submit_from_job_and_prompt_mutually_exclusive(daemon: ContractDaemon) -> None:
    """submit with both from_job and prompt returns invalid_request."""
    async with daemon.mcp_session() as session:
        tools = {t.name: t for t in (await session.list_tools()).tools}
        assert "from_job" in tools["submit"].input_schema.get("properties", {})
        resp = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "prompt": "Both set",
                "from_job": "some-job",
            },
        )
        assert resp["code"] == "invalid_request"


@pytest.mark.asyncio
async def test_submit_from_job_non_terminal_returns_invalid_state(daemon: ContractDaemon) -> None:
    """submit(from_job) on a running job returns invalid_state."""
    ready_file = daemon.ready_file("from_job.ready")
    async with daemon.mcp_session() as session:
        first = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "prompt": "E2E_MODE=block E2E_READY_NAME=from_job.ready",
            },
        )
        first_id = first["job"]["id"]
        wait_for_file(ready_file)

        resp = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "from_job": first_id},
        )
        assert resp["code"] == "invalid_state"
        await call_tool_json(session, "cancel", {"job_id": first_id})


@pytest.mark.asyncio
async def test_submit_from_job_no_next_target_returns_targets_unavailable(daemon: ContractDaemon) -> None:
    """submit(from_job) on a single-target profile without explicit target returns targets_unavailable."""
    async with daemon.mcp_session() as session:
        first = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "profile": "codex",
                "prompt": "E2E_MODE=codex",
            },
        )
        first_id = first["job"]["id"]
        await call_tool_json(session, "wait", {"job_ids": [first_id], "timeout_s": 15})

        resp = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "from_job": first_id},
        )
        assert resp["code"] == "targets_unavailable"


@pytest.mark.asyncio
async def test_wait_returns_job_attempts_and_result(daemon: ContractDaemon) -> None:
    """wait with timeout_s=0 reads a finished job with its attempts and result."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "agent": "advise", "prompt": "Check attempts"},
        )
        job_id = submitted["job"]["id"]
        await call_tool_json(session, "wait", {"job_ids": [job_id], "timeout_s": 15})

        got = await call_tool_json(session, "wait", {"job_ids": [job_id], "timeout_s": 0})
        assert got["job"]["id"] == job_id
        assert got["job"]["state"] == "succeeded"
        assert len(got["attempts"]) == 1
        assert "E2E backend completed" in got["result"]


@pytest.mark.asyncio
async def test_submit_rejects_removed_workflow_argument(daemon: ContractDaemon) -> None:
    """A v3 submit call with workflow fails with invalid_request and names agent."""
    async with daemon.mcp_session() as session:
        rejected = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "workflow": "advise", "prompt": "old shape"},
        )
        assert rejected["code"] == "invalid_request"
        assert "agent" in rejected["next_action"]


@pytest.mark.asyncio
async def test_list_returns_the_agent_names_that_profiles_map(daemon: ContractDaemon) -> None:
    """list returns each agent name that a profile maps, sorted."""
    async with daemon.mcp_session() as session:
        listed = await call_tool_json(session, "list", {"path": str(daemon.repo)})
        assert set(listed) == {"active", "recent", "agents", "profiles"}
        assert listed["agents"] == ["advise", "general", "review", "worker"]


@pytest.mark.asyncio
async def test_submit_review_of_validation_errors(daemon: ContractDaemon) -> None:
    """submit rejects review_of with from_job, >16 IDs, duplicates, or empty IDs with invalid_request naming review_of."""
    async with daemon.mcp_session() as session:
        tools = {t.name: t for t in (await session.list_tools()).tools}
        assert "review_of" in tools["submit"].input_schema.get("properties", {})

        conflict = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "from_job": "some-job", "review_of": ["worker-1"]},
        )
        assert conflict["code"] == "invalid_request"
        assert "review_of" in conflict["message"]

        cases = [
            [f"job-{i}" for i in range(17)],
            ["dup-1", "dup-1"],
            [""],
            ["job-1", ""],
        ]
        for bad_review_of in cases:
            resp = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "review",
                    "prompt": "Review changes",
                    "review_of": bad_review_of,
                },
            )
            assert resp["code"] == "invalid_request"
            assert "review_of" in resp["message"]
            assert "wait" not in resp["message"]


@pytest.mark.asyncio
async def test_submit_review_of_excludes_author_model_and_empty_keeps_default(daemon: ContractDaemon) -> None:
    """submit with review_of runs on an independent target; empty review_of keeps normal routing."""
    async with daemon.mcp_session() as session:
        worker = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "worker",
                "profile": "contract",
                "prompt": "Implement feature",
            },
        )
        impl_id = worker["job"]["id"]
        impl_done = await wait_for_job(session, impl_id, timeout_s=15)
        assert impl_done["job"]["target_id"] == "claude-primary"

        review = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "review",
                "profile": "contract",
                "prompt": "Review feature",
                "review_of": [impl_id],
            },
        )
        review_done = await wait_for_job(session, review["job"]["id"], timeout_s=15)
        assert review_done["job"]["state"] == "succeeded"
        assert review_done["job"]["target_id"] == "claude-secondary"

        plain = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "review",
                "profile": "contract",
                "session": "plain-review",
                "prompt": "Unconstrained review",
                "review_of": [],
            },
        )
        plain_done = await wait_for_job(session, plain["job"]["id"], timeout_s=15)
        assert plain_done["job"]["state"] == "succeeded"
        assert plain_done["job"]["target_id"] == "claude-primary"


def _fake_cli_lines(backend: str) -> list[str]:
    if backend == "claude":
        return [json.dumps({"type": "result", "subtype": "success", "result": "claude ok", "session_id": "cl-1"})]
    if backend == "codex":
        return [
            json.dumps({"type": "thread.started", "thread_id": "cdx-1"}),
            json.dumps({"type": "item.completed", "item": {"type": "agent_message", "id": "m1", "text": "codex ok"}}),
            json.dumps({"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 5}}),
        ]
    if backend == "pi":
        return [
            json.dumps({"type": "session", "id": "pi-1"}),
            json.dumps({"type": "turn_start"}),
            json.dumps({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "pi ok"}}),
            json.dumps({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "responseId": "r1",
                    "content": [{"type": "text", "text": "pi ok"}],
                    "usage": {"input": 10, "output": 5},
                },
            }),
            json.dumps({
                "type": "turn_end",
                "message": {
                    "role": "assistant",
                    "responseId": "r1",
                    "content": [{"type": "text", "text": "pi ok"}],
                    "usage": {"input": 10, "output": 5},
                },
            }),
        ]
    if backend == "agy":
        return [
            json.dumps({
                "event": "result",
                "result": {"conversation_id": "00000000-0000-0000-0000-000000000001", "response": "agy ok"},
            }),
        ]
    raise ValueError(f"Unsupported backend {backend}")


_CONTRACT_AGY_CATALOG = (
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


def _install_recording_cli(
    daemon: ContractDaemon,
    backend: str,
    record: Path,
    *,
    models_lines: tuple[str, ...] | None = None,
    models_count_file: Path | None = None,
    stderr_lines: tuple[str, ...] = (),
    exit_code: int = 0,
) -> Path:
    cfg = daemon.tmp_path / f"fake-{backend}-record.json"
    payload: dict[str, object] = {
        "name": backend,
        "lines": _fake_cli_lines(backend),
        "record": str(record),
        "exit_code": exit_code,
    }
    if stderr_lines:
        payload["stderr_lines"] = list(stderr_lines)
    if backend == "agy":
        payload["log_text"] = "Created conversation 00000000-0000-0000-0000-000000000001"
    if models_lines is not None:
        payload["models_lines"] = list(models_lines)
        payload["models_crlf"] = True
    if models_count_file is not None:
        payload["models_count_file"] = str(models_count_file)
    cfg.write_text(json.dumps(payload), encoding="utf-8")
    install_launcher(daemon.bin_dir, backend, FAKE_CLI, [str(cfg)])
    return cfg


def _has_subseq(argv: list[str], subseq: tuple[str, ...]) -> bool:
    size = len(subseq)
    return any(tuple(argv[idx : idx + size]) == subseq for idx in range(len(argv) - size + 1))


@pytest.mark.asyncio
async def test_submit_reasoning_reaches_fake_cli_for_claude_codex_and_pi(tmp_path: Path) -> None:
    """submit(reasoning='max') sends the backend-native flag to fake claude, codex, and pi CLIs."""
    daemon = ContractDaemon(tmp_path)
    records = {name: tmp_path / f"{name}-argv.json" for name in ("claude", "codex", "pi")}
    for name, record in records.items():
        _install_recording_cli(daemon, name, record)
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[[targets]]
id = "claude-r"
backend = "claude"
model = "m-claude"
reasoning = "low"

[[targets]]
id = "codex-r"
backend = "codex"
model = "m-codex"
reasoning = "low"
args = ["-c", "web_search=live"]

[[targets]]
id = "pi-r"
backend = "pi"
model = "m-pi"
reasoning = "low"

[profiles.p-claude]
advise = { targets = ["claude-r"], timeout_s = 30 }

[profiles.p-codex]
advise = { targets = ["codex-r"], timeout_s = 30 }

[profiles.p-pi]
advise = { targets = ["pi-r"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            for profile, backend, expected in (
                ("p-claude", "claude", ("--effort", "max")),
                ("p-codex", "codex", ("-c", "web_search=live", "--model", "m-codex", "-c", 'model_reasoning_effort="max"')),
                ("p-pi", "pi", ("--thinking", "max")),
            ):
                submitted = await call_tool_json(
                    session,
                    "submit",
                    {
                        "path": str(daemon.repo),
                        "agent": "advise",
                        "profile": profile,
                        "prompt": f"Run {backend}",
                        "reasoning": "max",
                    },
                )
                assert "job" in submitted, submitted
                assert submitted["job"]["reasoning"] == "max"
                waited = await wait_for_job(session, submitted["job"]["id"], timeout_s=15)
                assert waited["job"]["state"] == "succeeded"
                assert waited["job"]["reasoning"] == "max"
                assert [item["reasoning"] for item in waited["attempts"]] == ["max"]
                argv = json.loads(records[backend].read_text(encoding="utf-8"))["argv"]
                assert _has_subseq(argv, expected), argv
                assert "low" not in argv

            listed = await call_tool_json(session, "list", {"path": str(daemon.repo)})
            assert [item["reasoning"] for item in listed["recent"][:3]] == ["max", "max", "max"]
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_reasoning_precedence_submit_beats_profile_beats_target(tmp_path: Path) -> None:
    """Precedence is submit, then profile entry, then target.reasoning."""
    daemon = ContractDaemon(tmp_path)
    record = tmp_path / "claude-precedence.json"
    _install_recording_cli(daemon, "claude", record)
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[[targets]]
id = "claude-low"
backend = "claude"
model = "m-claude"
reasoning = "low"

[profiles.with-entry]
advise = { targets = ["claude-low"], timeout_s = 30, reasoning = "high" }

[profiles.without-entry]
advise = { targets = ["claude-low"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            # Target default applies when neither submit nor profile sets reasoning.
            target_only = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "agent": "advise", "profile": "without-entry", "prompt": "Target default"},
            )
            assert target_only["job"]["reasoning"] == ""
            waited_target = await wait_for_job(session, target_only["job"]["id"], timeout_s=15)
            assert waited_target["job"]["reasoning"] == ""
            assert [a["reasoning"] for a in waited_target["attempts"]] == ["low"]
            assert _has_subseq(json.loads(record.read_text(encoding="utf-8"))["argv"], ("--effort", "low"))

            # Profile entry applies when submit omits reasoning.
            profile_entry = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "agent": "advise", "profile": "with-entry", "prompt": "Profile default"},
            )
            assert profile_entry["job"]["reasoning"] == "high"
            waited_profile = await wait_for_job(session, profile_entry["job"]["id"], timeout_s=15)
            assert waited_profile["job"]["reasoning"] == "high"
            assert [a["reasoning"] for a in waited_profile["attempts"]] == ["high"]
            assert _has_subseq(json.loads(record.read_text(encoding="utf-8"))["argv"], ("--effort", "high"))

            # Submit reasoning overrides the profile entry.
            submit_wins = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "with-entry",
                    "prompt": "Submit wins",
                    "reasoning": "max",
                },
            )
            assert submit_wins["job"]["reasoning"] == "max"
            waited_submit = await wait_for_job(session, submit_wins["job"]["id"], timeout_s=15)
            assert waited_submit["job"]["reasoning"] == "max"
            assert [a["reasoning"] for a in waited_submit["attempts"]] == ["max"]
            assert _has_subseq(json.loads(record.read_text(encoding="utf-8"))["argv"], ("--effort", "max"))
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_rejects_invalid_reasoning_agy_and_pi_suffix_before_creating_job(tmp_path: Path) -> None:
    """Admission rejects unsupported backend values, missing agy variants, and pi suffix conflicts before writing a job."""
    daemon = ContractDaemon(tmp_path)
    pi_record = tmp_path / "pi-plain-argv.json"
    agy_record = tmp_path / "agy-plain-argv.json"
    _install_recording_cli(daemon, "pi", pi_record)
    _install_recording_cli(
        daemon, "agy", agy_record, models_lines=(*_CONTRACT_AGY_CATALOG, "fake-agy-low\tFake Agy (Low)"),
    )
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[[targets]]
id = "pi-plain"
backend = "pi"
model = "ollama/llama3:8b"

[[targets]]
id = "pi-suffixed"
backend = "pi"
model = "anthropic/claude-sonnet:high"
reasoning = "low"

[[targets]]
id = "agy-plain"
backend = "agy"
model = "fake-agy"

[profiles.profile-ultra-on-claude]
advise = { targets = ["claude-primary"], timeout_s = 30, reasoning = "ultra" }

[profiles.mixed-review]
review = { targets = ["claude-primary", "codex-primary"], timeout_s = 30 }

[profiles.pi-plain-prof]
advise = { targets = ["pi-plain"], timeout_s = 30 }

[profiles.pi-suffix-prof]
advise = { targets = ["pi-suffixed"], timeout_s = 30 }

[profiles.agy-override-prof]
advise = { targets = ["agy-nonstream"], timeout_s = 30, reasoning = "high" }

[profiles.agy-plain-prof]
advise = { targets = ["agy-plain"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            # Per-backend rejection on claude: names target, backend, and valid values in order.
            bad_ultra = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "agent": "advise", "prompt": "Bad", "reasoning": "ultra"},
            )
            assert bad_ultra["code"] == "invalid_request"
            assert "claude-primary" in bad_ultra["message"]
            assert "claude" in bad_ultra["message"]
            assert "low, medium, high, xhigh, max" in bad_ultra["message"]
            assert bad_ultra["next_action"]

            # Exact lowercase match: uppercase and whitespace are rejected without trimming.
            for bad_value in ("HIGH", " high", " "):
                rejected = await call_tool_json(
                    session,
                    "submit",
                    {"path": str(daemon.repo), "agent": "advise", "prompt": "Bad", "reasoning": bad_value},
                )
                assert rejected["code"] == "invalid_request"
                assert "claude-primary" in rejected["message"]

            # Profile entry value valid for codex is still rejected at admission on a claude route.
            profile_bad = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "profile-ultra-on-claude",
                    "prompt": "Bad profile",
                },
            )
            assert profile_bad["code"] == "invalid_request"
            assert "claude-primary" in profile_bad["message"]
            assert "low, medium, high, xhigh, max" in profile_bad["message"]

            # A listed agy model without the requested level is rejected for submit and profile reasoning.
            for args in (
                {"profile": "nonstream", "reasoning": "high"},
                {"profile": "agy-override-prof"},
            ):
                agy_bad = await call_tool_json(
                    session,
                    "submit",
                    {"path": str(daemon.repo), "agent": "advise", "prompt": "Agy", **args},
                )
                assert agy_bad["code"] == "invalid_request"
                assert "agy-nonstream" in agy_bad["message"]
                assert "fake-agy" in agy_bad["message"]
                assert "catalog" in agy_bad["message"].lower()

            # Pi target whose model already carries a :<level> suffix conflicts with a non-empty override.
            pi_conflict = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "pi-suffix-prof",
                    "prompt": "Pi conflict",
                    "reasoning": "medium",
                },
            )
            assert pi_conflict["code"] == "invalid_request"
            assert "pi-suffixed" in pi_conflict["message"]

            # None of the rejected submissions wrote a job row.
            assert daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"] == 0

            # Agy without an effective level submits unchanged and records '' on attempt.
            agy_ok = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "agent": "advise", "profile": "agy-plain-prof", "prompt": "Agy plain"},
            )
            assert "job" in agy_ok
            agy_done = await wait_for_job(session, agy_ok["job"]["id"], timeout_s=15)
            assert agy_done["job"]["state"] == "succeeded"
            assert [a["reasoning"] for a in agy_done["attempts"]] == [""]
            assert "--effort" not in json.loads(agy_record.read_text(encoding="utf-8"))["argv"]

            # Validation applies only to targets left after review_of exclusion.
            worker = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "agent": "worker", "profile": "contract", "prompt": "Impl"},
            )
            await wait_for_job(session, worker["job"]["id"], timeout_s=15)
            review = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "review",
                    "profile": "mixed-review",
                    "prompt": "E2E_MODE=codex",
                    "review_of": [worker["job"]["id"]],
                    "reasoning": "ultra",
                },
            )
            assert "job" in review, review
            review_done = await wait_for_job(session, review["job"]["id"], timeout_s=15)
            assert review_done["job"]["state"] == "succeeded"
            assert review_done["job"]["target_id"] == "codex-primary"
            assert review_done["job"]["reasoning"] == "ultra"
            assert [a["reasoning"] for a in review_done["attempts"]] == ["ultra"]

            # Pi model with a non-level colon suffix (:8b) accepts a reasoning override.
            pi_ok = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "pi-plain-prof",
                    "prompt": "Pi ok",
                    "reasoning": "medium",
                },
            )
            assert "job" in pi_ok, pi_ok
            assert pi_ok["job"]["reasoning"] == "medium"
            pi_done = await wait_for_job(session, pi_ok["job"]["id"], timeout_s=15)
            assert pi_done["job"]["state"] == "succeeded"
            assert [a["reasoning"] for a in pi_done["attempts"]] == ["medium"]
            assert _has_subseq(json.loads(pi_record.read_text(encoding="utf-8"))["argv"], ("--thinking", "medium"))
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_from_job_copies_replaces_and_revalidates_reasoning(tmp_path: Path) -> None:
    """from_job copies the source override by default, replaces it when set, and revalidates against the pinned target."""
    daemon = ContractDaemon(tmp_path)
    pi_record = tmp_path / "pi-plain-argv.json"
    agy_record = tmp_path / "agy-plain-argv.json"
    _install_recording_cli(daemon, "pi", pi_record)
    _install_recording_cli(daemon, "agy", agy_record)
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[profiles.mixed]
advise = { targets = ["codex-primary", "claude-primary"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            first = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "contract",
                    "prompt": "Source job",
                    "reasoning": "high",
                },
            )
            assert "job" in first, first
            first_id = first["job"]["id"]
            await wait_for_job(session, first_id, timeout_s=15)

            # Copy without reasoning keeps source override.
            copied = await call_tool_json(
                session,
                "submit",
                {"path": str(daemon.repo), "from_job": first_id},
            )
            assert copied["job"]["reasoning"] == "high"
            copied_done = await wait_for_job(session, copied["job"]["id"], timeout_s=15)
            assert copied_done["job"]["reasoning"] == "high"
            assert [a["reasoning"] for a in copied_done["attempts"]] == ["high"]

            # Replace override with a new valid value.
            replaced = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "from_job": first_id,
                    "target": "claude-secondary",
                    "reasoning": "low",
                },
            )
            assert replaced["job"]["reasoning"] == "low"
            replaced_done = await wait_for_job(session, replaced["job"]["id"], timeout_s=15)
            assert replaced_done["job"]["reasoning"] == "low"
            assert [a["reasoning"] for a in replaced_done["attempts"]] == ["low"]

            # Mixed route: validate only against the pinned target.
            mixed_src = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "mixed",
                    "prompt": "E2E_MODE=codex",
                    "reasoning": "medium",
                },
            )
            mixed_id = mixed_src["job"]["id"]
            await wait_for_job(session, mixed_id, timeout_s=15)

            pinned_codex = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "from_job": mixed_id,
                    "target": "codex-primary",
                    "reasoning": "ultra",
                },
            )
            assert "job" in pinned_codex, pinned_codex
            assert pinned_codex["job"]["reasoning"] == "ultra"
            pinned_done = await wait_for_job(session, pinned_codex["job"]["id"], timeout_s=15)
            assert pinned_done["job"]["state"] == "succeeded"
            assert [a["reasoning"] for a in pinned_done["attempts"]] == ["ultra"]

            count_before = daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"]
            pinned_claude_bad = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "from_job": mixed_id,
                    "target": "claude-primary",
                    "reasoning": "ultra",
                },
            )
            assert pinned_claude_bad["code"] == "invalid_request"
            assert "claude-primary" in pinned_claude_bad["message"]

            auto_next_bad = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "from_job": mixed_id,
                    "reasoning": "ultra",
                },
            )
            assert auto_next_bad["code"] == "invalid_request"
            assert "claude-primary" in auto_next_bad["message"]
            assert daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"] == count_before
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_agy_catalog_rewrite_validation_caching_and_review_of(tmp_path: Path) -> None:
    """Agy routes rewrite models through the cached catalog, reject missing variants, clear stale caches, and compare base names in review_of."""
    daemon = ContractDaemon(tmp_path)
    agy_record = tmp_path / "agy-argv.json"
    models_count = tmp_path / "agy-models-count.txt"
    agy_cfg = _install_recording_cli(
        daemon,
        "agy",
        agy_record,
        models_lines=_CONTRACT_AGY_CATALOG,
        models_count_file=models_count,
    )
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[[targets]]
id = "agy-argon-high"
backend = "agy"
model = "Gemini 4 Argon (High)"

[[targets]]
id = "agy-argon-medium"
backend = "agy"
model = "Gemini 4 Argon (Medium)"

[[targets]]
id = "agy-carbon-id"
backend = "agy"
model = "gemini-4-carbon"

[[targets]]
id = "agy-carbon-base"
backend = "agy"
model = "Gemini 4 Carbon"
reasoning = "high"

[profiles.argon]
worker = { targets = ["agy-argon-high"], timeout_s = 30 }
review = { targets = ["agy-argon-medium", "agy-carbon-id"], timeout_s = 30 }

[profiles.carbon-id]
advise = { targets = ["agy-carbon-id"], timeout_s = 30 }

[profiles.carbon-base]
advise = { targets = ["agy-carbon-base"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            # 1. Level display name rewritten to requested level, without --effort.
            argon_sub = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "worker",
                    "profile": "argon",
                    "prompt": "Argon medium",
                    "reasoning": "medium",
                },
            )
            assert "job" in argon_sub, argon_sub
            argon_done = await wait_for_job(session, argon_sub["job"]["id"], timeout_s=15)
            assert argon_done["job"]["state"] == "succeeded"
            assert argon_done["job"]["reasoning"] == "medium"
            assert [(a["reasoning"], a["model"]) for a in argon_done["attempts"]] == [
                ("medium", "Gemini 4 Argon (Medium)")
            ]
            argon_argv = json.loads(agy_record.read_text(encoding="utf-8"))["argv"]
            assert _has_subseq(argon_argv, ("--model", "Gemini 4 Argon (Medium)")), argon_argv
            assert "--effort" not in argon_argv
            assert models_count.read_text(encoding="utf-8") == "1"

            # 2. Base id rewritten to level id, reusing cached catalog without running agy models again.
            carbon_sub = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "carbon-id",
                    "prompt": "Carbon low",
                    "reasoning": "low",
                },
            )
            assert "job" in carbon_sub, carbon_sub
            carbon_done = await wait_for_job(session, carbon_sub["job"]["id"], timeout_s=15)
            assert carbon_done["job"]["state"] == "succeeded"
            assert [(a["reasoning"], a["model"]) for a in carbon_done["attempts"]] == [
                ("low", "gemini-4-carbon-low")
            ]
            carbon_argv = json.loads(agy_record.read_text(encoding="utf-8"))["argv"]
            assert _has_subseq(carbon_argv, ("--model", "gemini-4-carbon-low")), carbon_argv
            assert "--effort" not in carbon_argv
            assert models_count.read_text(encoding="utf-8") == "1"

            # 3. target.reasoning on agy rewrites base display name when submit/profile leave reasoning empty.
            target_level_sub = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "carbon-base",
                    "prompt": "Carbon target high",
                },
            )
            assert "job" in target_level_sub, target_level_sub
            target_level_done = await wait_for_job(session, target_level_sub["job"]["id"], timeout_s=15)
            assert target_level_done["job"]["state"] == "succeeded"
            assert target_level_done["job"]["reasoning"] == ""
            assert [(a["reasoning"], a["model"]) for a in target_level_done["attempts"]] == [
                ("high", "Gemini 4 Carbon (High)")
            ]
            assert models_count.read_text(encoding="utf-8") == "1"

            # 4. Reasoning xhigh on a model listed without XHigh returns invalid_request naming target, model, and levels.
            count_before = daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"]
            missing_xhigh = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "carbon-base",
                    "prompt": "Carbon xhigh",
                    "reasoning": "xhigh",
                },
            )
            assert missing_xhigh["code"] == "invalid_request"
            assert "agy-carbon-base" in missing_xhigh["message"]
            assert "Gemini 4 Carbon" in missing_xhigh["message"]
            assert "low, medium, high" in missing_xhigh["message"]
            assert daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"] == count_before

            # 5. review_of job that ran agy (High) excludes agy (Medium) of the same base model.
            impl_high = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "worker",
                    "profile": "argon",
                    "prompt": "Impl argon high",
                },
            )
            await wait_for_job(session, impl_high["job"]["id"], timeout_s=15)
            review = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "review",
                    "profile": "argon",
                    "prompt": "Review argon",
                    "review_of": [impl_high["job"]["id"]],
                },
            )
            assert "job" in review, review
            review_done = await wait_for_job(session, review["job"]["id"], timeout_s=15)
            assert review_done["job"]["state"] == "succeeded"
            assert review_done["job"]["target_id"] == "agy-carbon-id"
            assert models_count.read_text(encoding="utf-8") == "1"

            # 6. invalid model selection failure clears the catalog cache so the next admission refreshes it.
            stale_payload = json.loads(agy_cfg.read_text(encoding="utf-8"))
            stale_payload["lines"] = []
            stale_payload["stderr_lines"] = [
                "invalid model selection (Gemini 4 Argon (Medium)): model not available"
            ]
            stale_payload["exit_code"] = 1
            agy_cfg.write_text(json.dumps(stale_payload), encoding="utf-8")

            stale_sub = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "worker",
                    "profile": "argon",
                    "prompt": "Trigger stale catalog",
                    "reasoning": "medium",
                },
            )
            stale_done = await wait_for_job(session, stale_sub["job"]["id"], timeout_s=15)
            assert stale_done["job"]["state"] == "failed"

            ok_payload = json.loads(agy_cfg.read_text(encoding="utf-8"))
            ok_payload["lines"] = _fake_cli_lines("agy")
            ok_payload["stderr_lines"] = []
            ok_payload["exit_code"] = 0
            agy_cfg.write_text(json.dumps(ok_payload), encoding="utf-8")

            refreshed = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "carbon-id",
                    "prompt": "Refresh catalog",
                    "reasoning": "medium",
                },
            )
            assert "job" in refreshed, refreshed
            await wait_for_job(session, refreshed["job"]["id"], timeout_s=15)
            assert models_count.read_text(encoding="utf-8") == "2"
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_without_agy_on_path_returns_targets_unavailable_for_agy_and_allows_other_routes(
    tmp_path: Path,
) -> None:
    """With no agy on PATH, an agy route with a level returns targets_unavailable while non-agy routes still submit."""
    daemon = ContractDaemon(tmp_path)
    for item in daemon.bin_dir.glob("agy*"):
        item.unlink()
    orig_env = daemon.env

    def env_without_agy() -> dict[str, str]:
        env = orig_env()
        kept = [
            entry
            for entry in env.get("PATH", "").split(os.pathsep)
            if entry and shutil.which("agy", path=entry) is None
        ]
        filtered_path = os.pathsep.join(kept)
        if shutil.which("git", path=filtered_path) is None:
            real_git = shutil.which("git")
            if real_git is not None:
                git_dir = tmp_path / "git-only-bin"
                git_dir.mkdir(exist_ok=True)
                if os.name == "nt":
                    wrapper = git_dir / "git.cmd"
                    if not wrapper.exists():
                        wrapper.write_text(f'@"{real_git}" %*\r\n', encoding="utf-8")
                else:
                    link = git_dir / Path(real_git).name
                    if not link.exists():
                        link.symlink_to(real_git)
                filtered_path = f"{git_dir}{os.pathsep}{filtered_path}"
        env["PATH"] = filtered_path
        return env

    daemon.env = env_without_agy  # type: ignore[method-assign]
    write_config(
        daemon.home,
        port=daemon.port,
        extra_toml="""
[[targets]]
id = "agy-carbon"
backend = "agy"
model = "Gemini 4 Carbon"

[profiles.agy-only]
advise = { targets = ["agy-carbon"], timeout_s = 30 }
""",
    )
    daemon.start()
    try:
        async with daemon.mcp_session() as session:
            unavailable = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "agy-only",
                    "prompt": "Needs agy catalog",
                    "reasoning": "medium",
                },
            )
            assert unavailable["code"] == "targets_unavailable"
            assert unavailable["retry_after_s"] == 60
            assert daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"] == 0

            # A route without agy still submits and succeeds cleanly.
            claude_sub = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "advise",
                    "profile": "contract",
                    "prompt": "No agy on route",
                    "reasoning": "high",
                },
            )
            assert "job" in claude_sub, claude_sub
            claude_done = await wait_for_job(session, claude_sub["job"]["id"], timeout_s=15)
            assert claude_done["job"]["state"] == "succeeded"
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_submit_phase_binds_the_job_to_the_board_and_from_job_copies_it(daemon: ContractDaemon) -> None:
    """submit(phase) needs the board named by session and that phase; from_job copies board_id and phase."""
    root = str(daemon.repo)
    async with daemon.mcp_session() as session:
        created = await call_tool_json(session, "board_write", {
            "path": root, "slug": "phase-board", "op": "create",
            "data": {"phases": [{"number": 1, "title": "One", "files": ["a.txt"], "depends_on": []}]},
        })
        board_id = created["board"]["id"]
        request = {"path": root, "agent": "advise", "prompt": "Phase prompt"}
        missing = await call_tool_json(session, "submit", {**request, "session": "no-board", "phase": 1})
        assert missing["code"] == "invalid_request"
        assert "board_write" in missing["next_action"]
        unknown = await call_tool_json(session, "submit", {**request, "session": "phase-board", "phase": 2})
        assert unknown["code"] == "invalid_request"
        first = await call_tool_json(session, "submit", {**request, "session": "phase-board", "phase": 1})
        first_id = first["job"]["id"]
        assert first["job"]["phase"] == 1
        await call_tool_json(session, "wait", {"job_ids": [first_id], "timeout_s": 15})
        conflict = await call_tool_json(session, "submit", {"path": root, "from_job": first_id, "phase": 1})
        assert conflict["code"] == "invalid_request"
        second = await call_tool_json(session, "submit", {"path": root, "from_job": first_id})
        second_id = second["job"]["id"]
        assert second["job"]["phase"] == 1
        await call_tool_json(session, "wait", {"job_ids": [second_id], "timeout_s": 15})
        unbound = await call_tool_json(session, "submit", {**request, "session": "phase-board"})
        assert unbound["job"]["phase"] is None
        await call_tool_json(session, "wait", {"job_ids": [unbound["job"]["id"]], "timeout_s": 15})
    rows = daemon.query_db(
        "SELECT id, board_id, phase FROM jobs WHERE id IN (?, ?, ?)", (first_id, second_id, unbound["job"]["id"]),
    )
    stored = {row["id"]: (row["board_id"], row["phase"]) for row in rows}
    assert stored == {first_id: (board_id, 1), second_id: (board_id, 1), unbound["job"]["id"]: (None, None)}
