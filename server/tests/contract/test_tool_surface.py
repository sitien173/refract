"""Contract tests for the MCP tool surface and annotations."""

from __future__ import annotations

import pytest

from tests.contract.conftest import ContractDaemon

EXPECTED_TOOLS = frozenset(
    {
        "submit",
        "wait",
        "cancel",
        "answer",
        "list",
        "publish_progress",
    }
)


@pytest.mark.asyncio
async def test_mcp_exposes_exact_six_tools_and_annotations(daemon: ContractDaemon) -> None:
    """MCP exposes exactly the 6 tools."""
    async with daemon.mcp_session() as session:
        listing = await session.list_tools()
        tools = {tool.name: tool for tool in listing.tools}
        assert set(tools) == EXPECTED_TOOLS
        assert len(tools) == 6
        for removed in ("retry", "get", "card_create", "card_move", "card_list", "target", "profile", "agent"):
            assert removed not in tools

        pub_hints = tools["publish_progress"].annotations
        assert (
            pub_hints.read_only_hint,
            pub_hints.destructive_hint,
            pub_hints.idempotent_hint,
            pub_hints.open_world_hint,
        ) == (False, False, True, False)
