"""Contract tests for the skills extension on the running daemon."""

from __future__ import annotations

import hashlib
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

import pytest
from mcp import Client
from mcp.client.session import ClientSession
from mcp.shared.exceptions import MCPError
from mcp_types import Request, RequestParams
from pydantic import TypeAdapter

from tests.contract.conftest import ContractDaemon

CONTRACT_FILES = {"worker-contract.md", "erp.md", "notes-template.md", "journal-template.md"}
RESULT = TypeAdapter(dict[str, Any])


class _ListParams(RequestParams):
    cursor: str | None = None


class _GetParams(RequestParams):
    uri: str


class _ListRequest(Request[_ListParams, str]):
    method: str = "skills/list"


class _GetRequest(Request[_GetParams, str]):
    method: str = "skills/get"


@asynccontextmanager
async def _session(daemon: ContractDaemon, era: str) -> AsyncIterator[tuple[ClientSession, Any, str | None]]:
    if era == "handshake":
        async with daemon.mcp_session() as session:
            yield session, session.server_capabilities, session.instructions
    else:
        async with Client(daemon.mcp_url) as client:
            yield client.session, client.server_capabilities, client.instructions


async def _list(session: ClientSession) -> dict[str, Any]:
    return await session.send_request(_ListRequest(params=_ListParams()), RESULT)


async def _get(session: ClientSession, uri: str) -> dict[str, Any]:
    return await session.send_request(_GetRequest(params=_GetParams(uri=uri)), RESULT)


ERAS = pytest.mark.parametrize("era", ["handshake", "modern"])


@ERAS
@pytest.mark.asyncio
async def test_skills_capability_and_list(daemon: ContractDaemon, era: str) -> None:
    async with _session(daemon, era) as (session, capabilities, _):
        assert capabilities.resources is not None
        if era == "modern":
            # Protocol 2025-11-25 has no extensions capability, so only the modern era declares it.
            assert capabilities.extensions["io.modelcontextprotocol/skills"] == {}
        listed = await _list(session)
        assert listed["resultType"] == "complete"
        assert listed["ttlMs"] == 300_000
        assert listed["cacheScope"] == "public"
        assert "nextCursor" not in listed
        assert len(listed["skills"]) == 9
        for entry in listed["skills"]:
            name = entry["frontmatter"]["name"]
            assert entry["uri"] == f"skill://{name}/SKILL.md"
            got = await _get(session, entry["uri"])
            assert got["skill"] == entry
            for item in entry["resources"]:
                read = await session.read_resource(item["uri"])
                [content] = read.contents
                assert content.mime_type == "text/markdown"
                data = content.text.encode("utf-8")
                assert len(data) == item["size"]
                assert "sha256:" + hashlib.sha256(data).hexdigest() == item["digest"]


@ERAS
@pytest.mark.asyncio
async def test_unknown_skill_uri_is_invalid_params(daemon: ContractDaemon, era: str) -> None:
    async with _session(daemon, era) as (session, _, _):
        with pytest.raises(MCPError) as caught:
            await _get(session, "skill://missing/SKILL.md")
        assert caught.value.error.code == -32602
        with pytest.raises(MCPError) as caught:
            await session.read_resource("skill://missing/SKILL.md")
        assert caught.value.error.code == -32602


@ERAS
@pytest.mark.asyncio
async def test_instructions_name_contracts_folder(daemon: ContractDaemon, era: str) -> None:
    async with _session(daemon, era) as (_, _, instructions):
        [line] = [line for line in (instructions or "").splitlines() if line.startswith("Worker contracts: ")]
        folder = Path(line.removeprefix("Worker contracts: "))
        assert folder.is_absolute()
        assert CONTRACT_FILES <= {path.name for path in folder.iterdir()}
