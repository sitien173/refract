"""Contract tests for codex token accounting and per-attempt tokens."""

from __future__ import annotations

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job


@pytest.mark.asyncio
async def test_codex_context_used_is_null_when_unreported(daemon: ContractDaemon) -> None:
    """Codex reports no context size: context_used and window stay null, input and output stay."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "profile": "codex",
                "prompt": "E2E_MODE=codex",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"

    rows = daemon.query_db(
        "SELECT tok_context_used, tok_context_window, tok_input, tok_output FROM attempts WHERE job_id = ?",
        (job_id,),
    )
    assert len(rows) == 1
    row = rows[0]
    assert row["tok_input"] is not None
    assert row["tok_output"] is not None
    assert row["tok_context_used"] is None
    assert row["tok_context_window"] is None

    detail = await daemon.async_http_request("GET", f"/dashboard/api/jobs/{job_id}")
    assert detail.status == 200
    job_data = detail.json()
    tokens = job_data.get("result", {}).get("tokens") or job_data.get("tokens") or {}
    assert tokens, f"Missing tokens in job detail: {job_data}"
    assert tokens["context_used"] is None
    assert tokens["input"] == row["tok_input"]
    assert tokens["output"] == row["tok_output"]


@pytest.mark.asyncio
async def test_codex_per_attempt_tokens_cover_only_that_attempt(daemon: ContractDaemon) -> None:
    """Each attempt row records only that attempt's tokens, not cumulative totals across attempts."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "advise",
                "profile": "codex-retry",
                "prompt": "E2E_MODE=codex_fail_once_transient E2E_KEY=codex-retry-1",
            },
        )
        job_id = submitted["job"]["id"]
        waited = await wait_for_job(session, job_id, timeout_s=15)
        assert waited["job"]["state"] == "succeeded"

    rows = daemon.query_db(
        "SELECT seq, state, tok_input, tok_output FROM attempts WHERE job_id = ? ORDER BY seq",
        (job_id,),
    )
    assert [(r["seq"], r["state"], r["tok_input"], r["tok_output"]) for r in rows] == [
        (1, "failed", 1111, 22),
        (2, "succeeded", 5555, 66),
    ]
