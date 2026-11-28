"""Pilot tests for the Daemon tab."""

from __future__ import annotations

import pytest

pytest.importorskip("textual")

from refract.tui.app import RefractApp  # noqa: E402
from tests.tui.support import FakeClient, FakeOps, settle, text  # noqa: E402

SIZE = (140, 45)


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
async def test_restart_clears_the_restart_required_flag() -> None:
    app = RefractApp(client=FakeClient(), ops=FakeOps())
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        app.restart_required = True
        await press_button(pilot, "daemon-restart")
        assert app.restart_required is False
        assert "Restart required" not in text(pilot, "#app-status")
