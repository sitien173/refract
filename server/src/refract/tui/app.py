"""The Refract TUI app: header, tabs, key bindings, and the live event watcher."""

from __future__ import annotations

import threading
from pathlib import Path
from typing import Any, ClassVar

from textual.app import App, ComposeResult
from textual.binding import Binding, BindingType
from textual.widgets import Footer, Header, Static, TabbedContent, TabPane

from refract.tui.client import ApiError, DaemonClient, DaemonUnavailable
from refract.tui.screens import ConfirmScreen
from refract.tui.screens.config import ConfigPane
from refract.tui.screens.daemon import DaemonOps, DaemonPane
from refract.tui.screens.jobs import JobsPane
from refract.tui.screens.targets import TargetsPane

MAX_BACKOFF_S = 30.0


class RefractApp(App[None]):
    TITLE = "Refract"
    BINDINGS: ClassVar[list[BindingType]] = [Binding("q", "quit_app", "Quit")]
    CSS = "#app-status { height: 1; background: $panel; padding: 0 1; }"

    def __init__(
        self, client: Any = None, ops: Any = None, config_path: Path | None = None
    ) -> None:
        super().__init__()
        self.client = client or DaemonClient()
        self.ops = ops or DaemonOps()
        self.config_path = config_path
        self.daemon_state = "checking"
        self.restart_required = False
        self._stopping = threading.Event()
        self._watcher: threading.Thread | None = None

    def compose(self) -> ComposeResult:
        yield Header()
        yield Static("", id="app-status", markup=False)
        with TabbedContent(id="tabs"):
            with TabPane("Config", id="tab-config"):
                yield ConfigPane(self.config_path)
            with TabPane("Jobs", id="tab-jobs"):
                yield JobsPane()
            with TabPane("Targets", id="tab-targets"):
                yield TargetsPane()
            with TabPane("Daemon", id="tab-daemon"):
                yield DaemonPane()
        yield Footer()

    def on_mount(self) -> None:
        self.refresh_status()
        # A daemon thread, so a blocked stream read never delays exit.
        self._watcher = threading.Thread(
            target=self._watch_events, name="refract-tui-events", daemon=True
        )
        self._watcher.start()

    def on_unmount(self) -> None:
        self._stopping.set()

    def refresh_status(self) -> None:
        try:
            pane = self.query_one(ConfigPane)
            status = self.query_one("#app-status", Static)
        except Exception:  # noqa: BLE001 - widgets may not be mounted yet during startup or teardown
            return
        endpoint = None
        try:
            endpoint = self.client.endpoint()
        except (OSError, ValueError):
            pass
        where = f"{endpoint[0]}:{endpoint[1]}" if endpoint else "-"
        text = (
            f"Daemon: {self.daemon_state}  Endpoint: {where}  Config: {pane.status}  "
            f"Unsaved edits: {pane.edits}"
        )
        if self.restart_required:
            text += "  Restart required"
        status.update(text)

    def _watch_events(self) -> None:
        delay = 1.0
        while not self._stopping.is_set():
            try:
                if self.client.endpoint() is None:
                    raise DaemonUnavailable("The Refract daemon is not running.")
                self._ui(self._connected)
                delay = 1.0
                for frame in self.client.events(self._stopping):
                    self._ui(self._on_event, frame)
            except (DaemonUnavailable, ApiError, OSError, ValueError):
                self._ui(self._disconnected)
            if self._stopping.wait(delay):
                return
            delay = min(delay * 2, MAX_BACKOFF_S)

    def _ui(self, callback: Any, *args: Any) -> None:
        if self._stopping.is_set():
            return
        try:
            self.call_from_thread(callback, *args)
        except RuntimeError:
            self._stopping.set()

    def _connected(self) -> None:
        if self.daemon_state != "running":
            self.daemon_state = "running"
            self.daemon_changed()

    def _disconnected(self) -> None:
        self.daemon_state = "disconnected" if self.daemon_state == "running" else "not running"
        self.query_one(JobsPane).disconnected()
        self.query_one(TargetsPane).disconnected()
        self.refresh_status()

    def _on_event(self, frame: dict[str, Any]) -> None:
        jobs = self.query_one(JobsPane)
        jobs.refetch()
        if frame.get("job_id") == jobs.current_id or frame.get("kind") == "resync":
            jobs.load_detail()
        self.query_one(TargetsPane).refetch()

    def daemon_changed(self) -> None:
        """Refetch all daemon data after a connect or a daemon action."""
        self.query_one(JobsPane).refetch()
        self.query_one(TargetsPane).refetch()
        self.refresh_status()

    def action_quit_app(self) -> None:
        if self.query_one(ConfigPane).dirty:
            self.push_screen(
                ConfirmScreen("Quit and lose the unsaved config edits?"),
                lambda yes: self._quit() if yes else None,
            )
        else:
            self._quit()

    def _quit(self) -> None:
        self._stopping.set()
        self.exit()


def run() -> int:
    RefractApp().run()
    return 0


__all__ = ["RefractApp", "run"]
