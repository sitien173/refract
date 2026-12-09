"""Contract tests for automatic retry, fresh session, fallback, and replay_safe."""

from __future__ import annotations

import json
import subprocess
import sys

import pytest

from tests.contract.conftest import E2E_BACKEND, ContractDaemon, call_tool_json, wait_for_job


@pytest.mark.asyncio
async def test_automatic_retry_records_attempt_rows(daemon: ContractDaemon) -> None:
    """A transient failure on a replay-safe attempt retries on the same target and records attempts."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=fail_once_transient E2E_KEY=retry-1",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"

    rows = daemon.query_db(
        "SELECT seq, reason, target, state, replay_safe FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["target"], r["state"], r["replay_safe"]) for r in rows] == [
        (1, "initial", "claude-primary", "failed", 1),
        (2, "retry", "claude-primary", "succeeded", 1),
    ]


@pytest.mark.asyncio
async def test_context_overflow_triggers_one_fresh_session_attempt(daemon: ContractDaemon) -> None:
    """A context_overflow on a replay-safe attempt triggers one fresh_session attempt."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=fail_once_overflow E2E_KEY=overflow-1",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"

    rows = daemon.query_db(
        "SELECT seq, reason, state FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["state"]) for r in rows] == [
        (1, "initial", "failed"),
        (2, "fresh_session", "succeeded"),
    ]


@pytest.mark.asyncio
async def test_transient_failure_falls_back_to_next_target(daemon: ContractDaemon) -> None:
    """When same-target retries are exhausted on a replay-safe attempt, fallback tries the next target."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "profile": "fallback",
                "prompt": "E2E_MODE=fail_once_transient E2E_KEY=fallback-1",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"

    rows = daemon.query_db(
        "SELECT seq, reason, target, state FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["target"], r["state"]) for r in rows] == [
        (1, "initial", "claude-secondary", "failed"),
        (2, "fallback", "claude-primary", "succeeded"),
    ]


@pytest.mark.asyncio
async def test_no_automatic_rerun_after_tool_started(daemon: ContractDaemon) -> None:
    """An attempt that emitted tool.started has replay_safe=0 and is never automatically re-run."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=tool_then_fail_transient",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "failed"

    rows = daemon.query_db(
        "SELECT seq, reason, replay_safe FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["replay_safe"]) for r in rows] == [(1, "initial", 0)]


@pytest.mark.asyncio
async def test_no_automatic_rerun_after_question(daemon: ContractDaemon) -> None:
    """An attempt that asked a question has replay_safe=0 and is never automatically re-run."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=ask_then_fail_transient E2E_ASK: Proceed?",
            },
        )
        job_id = submitted["job"]["id"]

        # Await the worker question through wait(), then verify it is persisted and answer it.
        await wait_for_job(session, job_id, timeout_s=10)
        qrows = daemon.query_db("SELECT state FROM questions WHERE job_id = ?", (job_id,))
        assert [r["state"] for r in qrows] == ["open"]
        await call_tool_json(session, "answer", {"job_id": job_id, "answer": "yes"})

        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "failed"

    rows = daemon.query_db(
        "SELECT seq, reason, replay_safe FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["replay_safe"]) for r in rows] == [(1, "initial", 0)]


@pytest.mark.asyncio
async def test_no_automatic_rerun_on_non_streaming_target(daemon: ContractDaemon) -> None:
    """A non-streaming target has replay_safe=0 and is never automatically re-run."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "profile": "nonstream",
                "prompt": "E2E_MODE=fail_once_transient E2E_KEY=nonstream-1",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "failed"

    rows = daemon.query_db(
        "SELECT seq, reason, target, replay_safe FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["target"], r["replay_safe"]) for r in rows] == [
        (1, "initial", "agy-nonstream", 0)
    ]


@pytest.mark.asyncio
async def test_retry_fresh_session_and_fallback_keep_effective_reasoning_on_every_attempt(
    daemon: ContractDaemon,
) -> None:
    """Every attempt of one job through retry, fresh_session, and fallback records the same effective reasoning."""
    cases = (
        ("contract", "E2E_MODE=fail_once_transient E2E_KEY=reasoning-retry", "max", ["initial", "retry"]),
        ("contract", "E2E_MODE=fail_once_overflow E2E_KEY=reasoning-overflow", "high", ["initial", "fresh_session"]),
        ("fallback", "E2E_MODE=fail_once_transient E2E_KEY=reasoning-fallback", "medium", ["initial", "fallback"]),
    )
    async with daemon.mcp_session() as session:
        for profile, prompt, level, expected_reasons in cases:
            submitted = await call_tool_json(
                session,
                "submit",
                {
                    "path": str(daemon.repo),
                    "agent": "adviser",
                    "profile": profile,
                    "session": f"reasoning-{level}",
                    "prompt": prompt,
                    "reasoning": level,
                },
            )
            assert "job" in submitted, submitted
            job_id = submitted["job"]["id"]
            waited = await wait_for_job(session, job_id, timeout_s=15)
            assert waited["job"]["state"] == "succeeded"
            assert waited["job"]["reasoning"] == level
            assert [a["reason"] for a in waited["attempts"]] == expected_reasons
            assert [a["reasoning"] for a in waited["attempts"]] == [level, level]

            rows = daemon.query_db(
                "SELECT reason, reasoning FROM attempts WHERE job_id = ? ORDER BY seq",
                (job_id,),
            )
            assert [(r["reason"], r["reasoning"]) for r in rows] == [(r, level) for r in expected_reasons]


@pytest.mark.asyncio
async def test_transient_failure_after_tool_resumes_the_session_once(daemon: ContractDaemon) -> None:
    """A transient failure after a tool, with a session ID, resumes that session once on the same target."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=tool_session_fail_once",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"
        assert "RESUME_PROMPT received" in waited["result"]
        assert [(a["seq"], a["reason"], a["target"], a["state"]) for a in waited["attempts"]] == [
            (1, "initial", "claude-primary", "failed"),
            (2, "resume", "claude-primary", "succeeded"),
        ]

    rows = daemon.query_db(
        "SELECT seq, reason, target, state FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["target"], r["state"]) for r in rows] == [
        (1, "initial", "claude-primary", "failed"),
        (2, "resume", "claude-primary", "succeeded"),
    ]


@pytest.mark.asyncio
async def test_failed_resume_ends_the_job_failed_without_a_second_resume(daemon: ContractDaemon) -> None:
    """A transient failure of the resume ends the job failed with next_target set and no further attempt."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
                "prompt": "E2E_MODE=tool_session_fail_twice",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "failed"
        assert waited["failure_kind"] == "transient"
        assert waited["next_target"] == "claude-secondary"
        assert [(a["seq"], a["reason"], a["target"], a["state"]) for a in waited["attempts"]] == [
            (1, "initial", "claude-primary", "failed"),
            (2, "resume", "claude-primary", "failed"),
        ]

    rows = daemon.query_db(
        "SELECT seq, reason, target, state FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["reason"], r["target"], r["state"]) for r in rows] == [
        (1, "initial", "claude-primary", "failed"),
        (2, "resume", "claude-primary", "failed"),
    ]


# The fake CLI cannot import refract, so the test holds its own copy of the fixed text of RESUME_PROMPT.
RESUME_PROMPT_TEXT = (
    "Your previous turn stopped because of a provider error. Continue the task from where you stopped. "
    "Do not repeat completed steps. Give your final answer in the format the task requires."
)


@pytest.mark.parametrize(
    ("stdin", "tool_event", "text"),
    [
        ("E2E_MODE=tool_started", True, "Tool started completed"),
        ("Do the task", False, "E2E backend completed"),
        ("Your previous turn stopped. Start an unrelated task.", False, "E2E backend completed"),
        (RESUME_PROMPT_TEXT, False, "RESUME_PROMPT received"),
    ],
    ids=["explicit-mode-wins", "other-prompt-is-no-resume", "shared-prefix-is-no-resume", "continuation-prompt-resumes"],
)
def test_fake_cli_selects_a_resume_mode_only_for_the_continuation_prompt(
    stdin: str, tool_event: bool, text: str
) -> None:
    """A --resume session ID selects a resume mode only for a prompt with no E2E_MODE that equals the fixed continuation text."""
    completed = subprocess.run(
        [sys.executable, str(E2E_BACKEND), "--resume", "e2e-resume-ok"],
        input=stdin,
        capture_output=True,
        text=True,
        timeout=30,
        check=True,
    )
    events = [json.loads(line) for line in completed.stdout.splitlines()]
    assert any(e.get("type") == "assistant" for e in events) is tool_event
    assert events[-1]["result"] == text
