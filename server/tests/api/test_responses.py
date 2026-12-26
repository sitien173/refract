"""Byte limit, byte-safe truncation and result files of the MCP API, against a daemon."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.api.support import (
    bb_close_host_job,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
)
from tests.contract import conftest as contract_conftest
from tests.harness import MAX_RESPONSE_BYTES

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


async def _finished(daemon, root, result):
    """Finish a host job with result, and return its ID and the raw text that `wait` answers."""
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, _token = await bb_open_host_job(daemon, session, root)
        bb_close_host_job(daemon, job_id, "succeeded", result)
        response = await session.call_tool("wait", {"job_ids": [job_id], "timeout_s": 0})
    return job_id, response.content[0].text


@pytest.mark.asyncio
async def test_daemon_short_result_is_returned_whole_without_a_file(daemon, tmp_path):
    _job_id, text = await _finished(daemon, bb_project(tmp_path), "done")
    body = json.loads(text)
    assert (body["result"], body["truncated"], body["result_path"]) == ("done", False, None)

@pytest.mark.asyncio
@pytest.mark.parametrize("char", ["X", "é", "€", "𝄞", "\n", '"'])
async def test_daemon_long_result_is_cut_between_characters_and_stored_whole(daemon, tmp_path, char):
    full = "a" + char * 30_000 + "z"
    job_id, text = await _finished(daemon, bb_project(tmp_path), full)
    body = json.loads(text)
    assert body["truncated"] is True
    assert 0 < len(body["result"]) < len(full) and full.startswith(body["result"])
    assert chr(0xFFFD) not in text
    assert len(text.encode("utf-8")) < MAX_RESPONSE_BYTES
    path = Path(body["result_path"])
    assert path.name == f"{job_id}.md" and path.parent.resolve() == (daemon.home / "results").resolve()
    assert path.read_bytes().decode("utf-8") == full
    assert not list(path.parent.glob("*.tmp")) and not list(path.parent.glob(".result.*"))
