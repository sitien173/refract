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
        "board_read",
        "board_write",
        "board_post",
        "checkpoint",
        "open_host_job",
        "close_host_job",
    }
)


@pytest.mark.asyncio
async def test_mcp_exposes_exact_twelve_tools_and_annotations(daemon: ContractDaemon) -> None:
    """MCP exposes exactly the 12 tools."""
    async with daemon.mcp_session() as session:
        listing = await session.list_tools()
        tools = {tool.name: tool for tool in listing.tools}
        assert set(tools) == EXPECTED_TOOLS
        assert len(tools) == 12
        for removed in ("retry", "get", "card_create", "card_move", "card_list", "target", "profile", "agent"):
            assert removed not in tools

        pub_hints = tools["publish_progress"].annotations
        assert (
            pub_hints.read_only_hint,
            pub_hints.destructive_hint,
            pub_hints.idempotent_hint,
            pub_hints.open_world_hint,
        ) == (False, False, True, False)
        expected_hints = {
            "board_read": (True, False, True, False),
            "board_write": (False, False, False, False),
            "board_post": (False, False, False, False),
            "checkpoint": (False, True, False, False),
            "open_host_job": (False, False, False, False),
            "close_host_job": (False, True, False, False),
        }
        for name, hints in expected_hints.items():
            annotations = tools[name].annotations
            assert (
                annotations.read_only_hint,
                annotations.destructive_hint,
                annotations.idempotent_hint,
                annotations.open_world_hint,
            ) == hints, name
