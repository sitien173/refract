"""Daemon tab: state, doctor output, and start, stop, and restart."""

from __future__ import annotations

import json
from collections.abc import Callable

from textual import work
from textual.app import ComposeResult
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.widgets import Button, Static

from refract import cli
from refract.config.load import load_config

Out = Callable[[str], object]


class DaemonOps:
    """The daemon functions that the CLI also uses. Tests replace this object."""

    def reports(self) -> tuple[dict[str, object], dict[str, object]]:
        config = load_config()
        return cli.status_report(config)[0], cli.doctor_report(config)[0]

    def start(self, out: Out) -> bool:
        return cli.start_daemon(out)

    def stop(self, force: bool, out: Out) -> bool:
        return cli.stop_daemon(force, out)

    def restart(self, force: bool, out: Out) -> bool:
        return cli.restart_daemon(force, out)


class DaemonPane(Vertical):
    DEFAULT_CSS = """
    DaemonPane Horizontal { height: auto; }
    #daemon-message { height: auto; }
    """

    def compose(self) -> ComposeResult:
        yield Static("Daemon: checking...", id="daemon-state", markup=False)
        with Horizontal():
            yield Button("Refresh", id="daemon-refresh")
            yield Button("Start", id="daemon-start")
            yield Button("Stop", id="daemon-stop")
            yield Button("Force stop", id="daemon-force-stop", variant="warning")
            yield Button("Restart", id="daemon-restart")
        yield Static("", id="daemon-message", markup=False)
        with VerticalScroll():
            yield Static("", id="doctor-output", markup=False)

    def on_mount(self) -> None:
        self.refresh_state()

    @property
    def ops(self) -> DaemonOps:
        return self.app.ops  # type: ignore[attr-defined,no-any-return]

    @work(thread=True, exclusive=True, group="daemon-state")
    def refresh_state(self) -> None:
        try:
            status, doctor = self.ops.reports()
        except ValueError as exc:
            self.app.call_from_thread(self._show, f"Config error: {exc}", "")
            return
        running = "running" if status.get("running") else "not running"
        pid = f", pid {status['pid']}" if status.get("pid") else ""
        state = f"Daemon: {running} at {status.get('url')}{pid}"
        self.app.call_from_thread(self._show, state, "Doctor:\n" + json.dumps(doctor, indent=2))

    def _show(self, state: str, doctor: str) -> None:
        self.query_one("#daemon-state", Static).update(state)
        self.query_one("#doctor-output", Static).update(doctor)

    def on_button_pressed(self, event: Button.Pressed) -> None:
        action = (event.button.id or "").removeprefix("daemon-")
        if action == "refresh":
            self.refresh_state()
        elif action:
            self.query_one("#daemon-message", Static).update(f"Running {action}...")
            self._control(action)

    @work(thread=True, exclusive=True, group="daemon-control")
    def _control(self, action: str) -> None:
        lines: list[str] = []
        out = lines.append
        if action == "start":
            self.ops.start(out)
        elif action == "stop":
            self.ops.stop(False, out)
        elif action == "force-stop":
            self.ops.stop(True, out)
        elif action == "restart":
            if self.ops.restart(False, out):
                self.app.restart_required = False  # type: ignore[attr-defined]
        text = "\n".join(str(line) for line in lines)
        if any(str(line).startswith("Refused:") for line in lines):
            text += "\nPress Force stop to stop the daemon and its running jobs."
        self.app.call_from_thread(self._controlled, text)

    def _controlled(self, text: str) -> None:
        self.query_one("#daemon-message", Static).update(text)
        self.refresh_state()
        self.app.daemon_changed()  # type: ignore[attr-defined]


__all__ = ["DaemonOps", "DaemonPane"]
