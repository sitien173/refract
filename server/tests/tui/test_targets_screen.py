"""Pilot tests for the Targets tab with a fake daemon client."""

from __future__ import annotations

import pytest

pytest.importorskip("textual")

from textual.widgets import DataTable  # noqa: E402

from refract.tui.app import RefractApp  # noqa: E402
from refract.tui.client import ApiError  # noqa: E402
from refract.tui.screens.targets import TargetsPane  # noqa: E402
from tests.tui.support import FakeClient, FakeOps, settle, text  # noqa: E402

SIZE = (160, 45)
TARGET = {
    "id": "a",
    "backend": "codex",
    "model": "m",
    "healthy": True,
    "breaker_state": "closed",
    "active": 1,
    "max_concurrency": 2,
    "cooldown_s": 0,
}


@pytest.mark.asyncio
async def test_targets_tab_shows_health_and_config_state() -> None:
    client = FakeClient()
    client.targets_reply = {
        "targets": [TARGET, dict(TARGET, id="b", healthy=False, breaker_state="open")],
        "config": {
            "valid": False,
            "source_path": "/h/config.toml",
            "revision": "abc",
            "latest_error": "bad key",
        },
    }
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        table = app.query_one("#targets-table", DataTable)
        assert table.row_count == 2
        assert table.get_row("b")[3:5] == ["no", "open"]
        assert table.get_row("a")[5] == "1/2"
        config = text(pilot, "#targets-config")
        assert config.startswith("Daemon config not valid: /h/config.toml revision abc")
        assert "Latest error: bad key" in config


@pytest.mark.asyncio
async def test_targets_api_error_shows_code_and_recovery() -> None:
    client = FakeClient()
    client.errors["targets"] = ApiError(503, "runtime_unavailable", "Not ready.", "Retry later.")
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert (
            text(pilot, "#targets-notice")
            == "runtime_unavailable: Not ready. Recovery: Retry later."
        )


@pytest.mark.asyncio
async def test_targets_disconnect_keeps_the_last_rows() -> None:
    client = FakeClient()
    client.targets_reply = {"targets": [TARGET], "config": {"valid": True}}
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        client.down = True
        app.query_one(TargetsPane).refetch()
        await settle(pilot)
        assert app.query_one("#targets-table", DataTable).row_count == 1
        assert text(pilot, "#targets-notice").startswith("Disconnected from the daemon.")
