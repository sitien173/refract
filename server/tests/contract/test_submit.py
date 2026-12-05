"""Contract tests for submit, from_job, and get."""

from __future__ import annotations

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_file, wait_for_job


@pytest.mark.asyncio
async def test_submit_and_wait_succeeds(daemon: ContractDaemon) -> None:
    """Submitting a job and waiting on it reaches succeeded with output."""
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "adviser",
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
                "agent": "adviser",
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
        assert waited["job"]["agent"] == "adviser"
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
                "agent": "adviser",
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
                "agent": "adviser",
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
                "agent": "adviser",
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
            {"path": str(daemon.repo), "agent": "adviser", "prompt": "Check attempts"},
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
            {"path": str(daemon.repo), "workflow": "consult", "prompt": "old shape"},
        )
        assert rejected["code"] == "invalid_request"
        assert "agent" in rejected["next_action"]


@pytest.mark.asyncio
async def test_list_returns_agents_from_catalog(daemon: ContractDaemon) -> None:
    """list returns the starter agents with name, description, source, rules, and fallback."""
    async with daemon.mcp_session() as session:
        listed = await call_tool_json(session, "list", {"path": str(daemon.repo)})
        assert set(listed) == {"active", "recent", "agents", "profiles"}
        names = [agent["name"] for agent in listed["agents"]]
        assert names == ["adviser", "code-review", "general", "worker-implement"]
        assert all(set(agent) == {"name", "description", "source", "rules", "fallback"} for agent in listed["agents"])
        assert {agent["source"] for agent in listed["agents"]} == {"global"}


@pytest.mark.asyncio
async def test_submit_review_of_validation_errors(daemon: ContractDaemon) -> None:
    """submit rejects review_of with from_job, >16 IDs, duplicates, or empty IDs with invalid_request naming review_of."""
    async with daemon.mcp_session() as session:
        tools = {t.name: t for t in (await session.list_tools()).tools}
        assert "review_of" in tools["submit"].input_schema.get("properties", {})

        conflict = await call_tool_json(
            session,
            "submit",
            {"path": str(daemon.repo), "from_job": "some-job", "review_of": ["impl-1"]},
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
                    "agent": "code-review",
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
        impl = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "worker-implement",
                "profile": "contract",
                "prompt": "Implement feature",
            },
        )
        impl_id = impl["job"]["id"]
        impl_done = await wait_for_job(session, impl_id, timeout_s=15)
        assert impl_done["job"]["target_id"] == "claude-primary"

        review = await call_tool_json(
            session,
            "submit",
            {
                "path": str(daemon.repo),
                "agent": "code-review",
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
                "agent": "code-review",
                "profile": "contract",
                "session": "plain-review",
                "prompt": "Unconstrained review",
                "review_of": [],
            },
        )
        plain_done = await wait_for_job(session, plain["job"]["id"], timeout_s=15)
        assert plain_done["job"]["state"] == "succeeded"
        assert plain_done["job"]["target_id"] == "claude-primary"
