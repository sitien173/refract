"""Pilot tests for the Daemon tab."""

from __future__ import annotations

import pytest

pytest.importorskip("textual")

from textual.widgets import DataTable, Static, TabbedContent, TabPane

from refract.tui.app import RefractApp
from refract.tui.client import ApiError
from refract.tui.screens.daemon import DaemonPane
from refract.tui.screens.jobs import DISCONNECTED, DOWN
from tests.tui.support import FakeClient, FakeOps, settle, text

SIZE = (140, 45)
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


def pane_text(pane: DaemonPane, selector: str) -> str:
    return str(pane.query_one(selector, Static).render())


async def press_button(pilot, button_id: str) -> None:
    pilot.app.query_one("#tabs").active = "tab-daemon"
    await pilot.pause()
    await pilot.click(f"#{button_id}")
    await settle(pilot)


@pytest.mark.asyncio
async def test_daemon_tab_shows_state_and_doctor_output() -> None:
    app = RefractApp(client=FakeClient(), ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert text(pilot, "#daemon-state") == "Daemon: running at http://127.0.0.1:8765, pid 42"
        assert '"home_writable": true' in text(pilot, "#doctor-output")


@pytest.mark.parametrize(
    ("button", "call", "message"),
    [
        ("daemon-start", ("start",), "Started the Refract daemon."),
        ("daemon-stop", ("stop", False), "Stopped the Refract daemon."),
        ("daemon-force-stop", ("stop", True), "Stopped the Refract daemon."),
        ("daemon-restart", ("restart", False), "Started the Refract daemon."),
    ],
    ids=["start", "stop", "force-stop", "restart"],
)
@pytest.mark.asyncio
async def test_daemon_buttons_call_the_cli_operations(button, call, message) -> None:
    ops = FakeOps()
    app = RefractApp(client=FakeClient(), ops=ops)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await press_button(pilot, button)
        assert ops.calls == [call]
        assert text(pilot, "#daemon-message") == message


@pytest.mark.asyncio
async def test_refused_stop_suggests_force_stop() -> None:
    ops = FakeOps()
    ops.refuse_stop = True
    app = RefractApp(client=FakeClient(), ops=ops)
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await press_button(pilot, "daemon-stop")
        message = text(pilot, "#daemon-message")
        assert message.startswith("Refused: 1 running, 0 queued job(s).")
        assert "Force stop" in message


@pytest.mark.asyncio
async def test_daemon_tab_shows_target_health_and_config_state() -> None:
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
        pane = app.query_one(DaemonPane)
        table = pane.query_one("#targets-table", DataTable)
        assert [str(col.label) for col in table.ordered_columns] == [
            "ID",
            "Backend",
            "Model",
            "Healthy",
            "Breaker",
            "Active",
            "Cooldown s",
        ]
        assert table.row_count == 2
        assert table.get_row("b")[3:5] == ["no", "open"]
        assert table.get_row("a")[5] == "1/2"
        config = pane_text(pane, "#targets-config")
        assert config.startswith("Daemon config not valid: /h/config.toml revision abc")
        assert "Latest error: bad key" in config


@pytest.mark.asyncio
async def test_daemon_targets_api_error_shows_code_and_recovery() -> None:
    client = FakeClient()
    client.errors["targets"] = ApiError(503, "runtime_unavailable", "Not ready.", "Retry later.")
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(DaemonPane)
        assert (
            pane_text(pane, "#targets-notice")
            == "runtime_unavailable: Not ready. Recovery: Retry later."
        )


@pytest.mark.asyncio
async def test_daemon_targets_disconnect_keeps_the_last_rows() -> None:
    client = FakeClient()
    client.targets_reply = {"targets": [TARGET], "config": {"valid": True}}
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(DaemonPane)
        client.down = True
        pane.refetch()
        await settle(pilot)
        assert pane.query_one("#targets-table", DataTable).row_count == 1
        assert pane_text(pane, "#targets-notice") == DISCONNECTED


@pytest.mark.asyncio
async def test_daemon_targets_down_shows_not_running_notice() -> None:
    client = FakeClient()
    client.down = True
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(DaemonPane)
        assert pane_text(pane, "#targets-notice") == DOWN


@pytest.mark.asyncio
async def test_app_watcher_updates_daemon_pane_targets() -> None:
    client = FakeClient()
    client.targets_reply = {"targets": [], "config": {"valid": True}}
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(DaemonPane)
        client.targets_reply = {"targets": [TARGET], "config": {"valid": True}}
        app._on_event({"job_id": "job-1", "kind": "state"})
        await settle(pilot)
        assert pane.query_one("#targets-table", DataTable).row_count == 1
        app._disconnected()
        await pilot.pause()
        assert pane_text(pane, "#targets-notice") == DISCONNECTED


@pytest.mark.asyncio
async def test_app_opens_on_overview_switches_tabs_with_number_keys_and_quits() -> None:
    client = FakeClient()
    client.live_reply = {
        "generated_at": "t1",
        "counts": {"queued": 3, "running": 2},
        "jobs": [],
    }
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert [pane.id for pane in app.query(TabPane)] == [
            "tab-overview",
            "tab-jobs",
            "tab-events",
            "tab-insights",
            "tab-daemon",
        ]
        tabs = app.query_one("#tabs", TabbedContent)
        assert tabs.active == "tab-overview"
        assert (
            text(pilot, "#app-status")
            == "Daemon: running  Endpoint: 127.0.0.1:8765  Running: 2  Queued: 3"
        )
        for key, tab_id in (
            ("2", "tab-jobs"),
            ("3", "tab-events"),
            ("4", "tab-insights"),
            ("5", "tab-daemon"),
            ("1", "tab-overview"),
        ):
            await pilot.press(key)
            await pilot.pause()
            assert tabs.active == tab_id
        await pilot.press("q")
        await pilot.pause()
        assert not app.is_running
    assert app.return_code == 0


@pytest.mark.asyncio
async def test_app_status_line_when_daemon_down() -> None:
    client = FakeClient()
    client.down = True
    app = RefractApp(client=client, ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        assert (
            text(pilot, "#app-status")
            == "Daemon: not running  Endpoint: -  Running: -  Queued: -"
        )
