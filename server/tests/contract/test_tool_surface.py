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
        "target",
        "profile",
        "agent",
        "publish_progress",
    }
)


@pytest.mark.asyncio
async def test_mcp_exposes_exact_nine_tools_and_annotations(daemon: ContractDaemon) -> None:
    """MCP exposes exactly the 9 tools and the config tools are destructive."""
    async with daemon.mcp_session() as session:
        listing = await session.list_tools()
        tools = {tool.name: tool for tool in listing.tools}
        assert set(tools) == EXPECTED_TOOLS
        assert len(tools) == 9
        for removed in ("retry", "get", "card_create", "card_move", "card_list"):
            assert removed not in tools

        for name in ("target", "profile", "agent"):
            hints = tools[name].annotations
            assert (hints.read_only_hint, hints.destructive_hint, hints.idempotent_hint, hints.open_world_hint) == (
                False, True, False, False,
            )
        pub_hints = tools["publish_progress"].annotations
        assert (
            pub_hints.read_only_hint,
            pub_hints.destructive_hint,
            pub_hints.idempotent_hint,
            pub_hints.open_world_hint,
        ) == (False, False, True, False)
