"""Daemon tab: state, target health, config state, doctor output, and start, stop, and restart."""

from __future__ import annotations

import json
from collections.abc import Callable
from typing import Any

from textual import work
from textual.app import ComposeResult
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.widgets import Button, DataTable, Static

from refract import cli
from refract.config.load import load_config
from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens.jobs import DISCONNECTED, DOWN

Out = Callable[[str], object]
REFRESH_S = 10.0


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
    #daemon-state, #daemon-message, #targets-notice, #targets-config { height: auto; }
    #targets-table { height: 1fr; }
    DaemonPane VerticalScroll { height: 1fr; }
    """

    def __init__(self) -> None:
        super().__init__(id="daemon-pane")
        self.loaded = False

    def compose(self) -> ComposeResult:
        yield Static("Daemon: checking...", id="daemon-state", markup=False)
        with Horizontal():
            yield Button("Refresh", id="daemon-refresh")
            yield Button("Start", id="daemon-start")
            yield Button("Stop", id="daemon-stop")
            yield Button("Force stop", id="daemon-force-stop", variant="warning")
            yield Button("Restart", id="daemon-restart")
        yield Static("", id="daemon-message", markup=False)
        yield Static("", id="targets-notice", markup=False)
        yield Static("", id="targets-config", markup=False)
        yield DataTable(id="targets-table", cursor_type="row")
        with VerticalScroll():
            yield Static("", id="doctor-output", markup=False)

    def on_mount(self) -> None:
        self.query_one("#targets-table", DataTable).add_columns(
            "ID", "Backend", "Model", "Healthy", "Breaker", "Active", "Cooldown s"
        )
        self.refresh_state()
        self.refetch()
        self.set_interval(REFRESH_S, self.refetch)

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

    @work(thread=True, exclusive=True, group="targets")
    def refetch(self) -> None:
        try:
            data = self.app.client.targets()  # type: ignore[attr-defined]
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
        except ApiError as exc:
            self.app.call_from_thread(self._targets_notice, exc.describe())
        else:
            self.app.call_from_thread(self._show_targets, data)

    def _targets_notice(self, text: str) -> None:
        self.query_one("#targets-notice", Static).update(text)

    def disconnected(self) -> None:
        self._targets_notice(DISCONNECTED if self.loaded else DOWN)

    def _show_targets(self, data: dict[str, Any]) -> None:
        self.loaded = True
        self._targets_notice("")
        config = data.get("config") or {}
        state = "valid" if config.get("valid") else "not valid"
        revision = str(config.get("revision") or "-")[:12]
        text = f"Daemon config {state}: {config.get('source_path') or '-'} revision {revision}"
        if config.get("latest_error"):
            text += f"\nLatest error: {config['latest_error']}"
        self.query_one("#targets-config", Static).update(text)
        table = self.query_one("#targets-table", DataTable)
        table.clear()
        for target in data.get("targets") or []:
            table.add_row(
                target.get("id", ""),
                target.get("backend", ""),
                target.get("model", ""),
                "yes" if target.get("healthy") else "no",
                target.get("breaker_state", ""),
                f"{target.get('active', 0)}/{target.get('max_concurrency', '')}",
                str(target.get("cooldown_s", "")),
                key=str(target.get("id")),
            )

    def on_button_pressed(self, event: Button.Pressed) -> None:
        action = (event.button.id or "").removeprefix("daemon-")
        if action == "refresh":
            self.refresh_state()
            self.refetch()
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
            self.ops.restart(False, out)
        text = "\n".join(str(line) for line in lines)
        if any(str(line).startswith("Refused:") for line in lines):
            text += "\nPress Force stop to stop the daemon and its running jobs."
        self.app.call_from_thread(self._controlled, text)

    def _controlled(self, text: str) -> None:
        self.query_one("#daemon-message", Static).update(text)
        self.refresh_state()
        self.app.daemon_changed()  # type: ignore[attr-defined]


__all__ = ["DaemonOps", "DaemonPane"]
