"""Pilot tests for the Insights tab with a fake daemon client."""

from __future__ import annotations

from typing import Any

import pytest

pytest.importorskip("textual")

from textual.app import App, ComposeResult
from textual.widgets import DataTable, Select, TabbedContent

from refract.tui.app import RefractApp
from refract.tui.client import ApiError
from refract.tui.screens.insights import InsightsPane
from refract.tui.screens.jobs import DISCONNECTED, DOWN
from tests.tui.support import FakeClient, FakeOps, settle, text

SIZE = (160, 45)


class InsightsHostApp(App[None]):
    def __init__(self, client: FakeClient) -> None:
        super().__init__()
        self.client = client

    def compose(self) -> ComposeResult:
        yield InsightsPane()


def sample_stats(days: int = 7) -> dict[str, Any]:
    return {
        "days": days,
        "work_delegated": {
            "by_agent": {
                "worker-implement": {"succeeded": 3, "failed": 1},
                "review": {"succeeded": 2},
            },
            "by_state": {"succeeded": 5, "failed": 1, "cancelled": 1},
            "breakdown": [],
            "worker_hours": 2.5,
            "success_rate": 5 / 6,
            "daily": {"2026-12-08": {"succeeded": 5, "failed": 1}},
        },
        "failover_saves": {
            "skipped_targets": 2,
            "retries": 3,
            "attempts_by_reason": {"initial": 6, "retry": 2, "fallback": 1},
            "unknown_skipped_targets": 0,
            "unknown_attempts": 0,
        },
        "tokens": {
            "by_backend": {
                "codex": {
                    "input": 1000,
                    "uncached_input": 600,
                    "output": 250,
                    "cache_read": 400,
                    "cache_write": 50,
                    "jobs": 4,
                    "cache_hit_ratio": 0.4,
                },
            },
            "by_model": {
                "gpt-5": {
                    "input": 1000,
                    "uncached_input": 600,
                    "output": 250,
                    "cache_read": 400,
                    "cache_write": 50,
                    "jobs": 4,
                    "cache_hit_ratio": 0.4,
                },
            },
            "by_target": {
                "codex-1": {
                    "input": 1000,
                    "uncached_input": 600,
                    "output": 250,
                    "cache_read": 400,
                    "cache_write": 50,
                    "jobs": 4,
                    "cache_hit_ratio": 0.4,
                },
            },
        },
    }


@pytest.mark.asyncio
async def test_insights_fetches_only_when_first_shown_and_renders_all_sections() -> None:
    client = FakeClient()
    client.stats_reply = sample_stats(7)
    app = InsightsHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == []

        pane = app.query_one(InsightsPane)
        pane.ensure_loaded()
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7)]

        # Calling ensure_loaded a second time does not refetch.
        pane.ensure_loaded()
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7)]

        summary = text(pilot, "#insights-summary")
        assert "83.3%" in summary
        assert "2.50" in summary
        assert "succeeded=5" in summary
        assert "failed=1" in summary
        assert "worker-implement" in summary
        assert "review" in summary
        assert "skipped targets 2" in summary.lower()
        assert "retries 3" in summary.lower()
        assert "fallback=1" in summary
        assert "initial=6" in summary

        for selector, first_col, row_key in (
            ("#insights-tokens-backend", "Backend", "codex"),
            ("#insights-tokens-model", "Model", "gpt-5"),
            ("#insights-tokens-target", "Target", "codex-1"),
        ):
            table = pane.query_one(selector, DataTable)
            assert [str(col.label) for col in table.ordered_columns] == [
                first_col,
                "Input",
                "Output",
                "Cache read",
                "Cache write",
                "Jobs",
                "Cache hit",
            ]
            assert table.get_row(row_key) == [row_key, "1000", "250", "400", "50", "4", "40.0%"]


@pytest.mark.asyncio
async def test_insights_day_selector_and_refresh_key_fetch_new_window() -> None:
    client = FakeClient()
    client.stats_reply = sample_stats(7)
    stats_30 = sample_stats(30)
    stats_30["work_delegated"]["worker_hours"] = 12.75
    client.stats_by_days[30] = stats_30
    client.stats_by_days[1] = sample_stats(1)
    client.stats_by_days[365] = sample_stats(365)

    app = InsightsHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        pane = app.query_one(InsightsPane)
        pane.ensure_loaded()
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7)]

        selector = pane.query_one("#insights-days", Select)
        selector.value = 30
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [
            ("stats", 7),
            ("stats", 30),
        ]
        assert "12.75" in text(pilot, "#insights-summary")

        selector.value = 1
        await settle(pilot)
        selector.value = 365
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [
            ("stats", 7),
            ("stats", 30),
            ("stats", 1),
            ("stats", 365),
        ]

        pane.query_one("#insights-tokens-backend", DataTable).focus()
        await pilot.pause()
        await pilot.press("r")
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"][-1] == ("stats", 365)
        assert len([call for call in client.calls if call[0] == "stats"]) == 5


@pytest.mark.asyncio
async def test_insights_api_error_and_down_and_disconnect_notices() -> None:
    client = FakeClient()
    client.down = True
    app = InsightsHostApp(client)
    async with app.run_test(size=SIZE) as pilot:
        pane = app.query_one(InsightsPane)
        pane.ensure_loaded()
        await settle(pilot)
        assert text(pilot, "#insights-notice") == DOWN

    client2 = FakeClient()
    client2.stats_reply = sample_stats(7)
    app2 = InsightsHostApp(client2)
    async with app2.run_test(size=SIZE) as pilot:
        pane = app2.query_one(InsightsPane)
        pane.ensure_loaded()
        await settle(pilot)
        assert text(pilot, "#insights-notice") == ""
        assert pane.query_one("#insights-tokens-backend", DataTable).row_count == 1

        client2.errors["stats"] = ApiError(500, "stats_failed", "Query failed.", "Retry later.")
        pane.refetch()
        await settle(pilot)
        assert (
            text(pilot, "#insights-notice")
            == "stats_failed: Query failed. Recovery: Retry later."
        )
        assert pane.query_one("#insights-tokens-backend", DataTable).row_count == 1

        client2.errors.clear()
        client2.down = True
        pane.refetch()
        await settle(pilot)
        assert text(pilot, "#insights-notice") == DISCONNECTED
        assert pane.query_one("#insights-tokens-backend", DataTable).row_count == 1


@pytest.mark.asyncio
async def test_app_insights_tab_fetches_lazily_on_key_4_and_refreshes_on_r() -> None:
    client = FakeClient()
    client.stats_reply = sample_stats(7)
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == []

        await pilot.press("4")
        await settle(pilot)
        assert app.query_one("#tabs", TabbedContent).active == "tab-insights"
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7)]
        assert "83.3%" in text(pilot, "#insights-summary")

        await pilot.press("1")
        await pilot.pause()
        await pilot.press("4")
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7)]

        await pilot.press("r")
        await settle(pilot)
        assert [call for call in client.calls if call[0] == "stats"] == [("stats", 7), ("stats", 7)]
