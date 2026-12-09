"""The Refract TUI app: header, tabs, key bindings, and the live event watcher."""

from __future__ import annotations

import threading
from typing import Any, ClassVar

from textual.app import App, ComposeResult
from textual.binding import Binding, BindingType
from textual.widgets import Footer, Header, Static, TabbedContent, TabPane

from refract.tui.client import ApiError, DaemonClient, DaemonUnavailable
from refract.tui.screens.daemon import DaemonOps, DaemonPane
from refract.tui.screens.events import EventsPane
from refract.tui.screens.insights import InsightsPane
from refract.tui.screens.jobs import JobsPane
from refract.tui.screens.overview import OverviewPane

MAX_BACKOFF_S = 30.0
JOB_CACHE_LIMIT = 2000
TAB_FOCUS_TARGETS: dict[str, str] = {
    "tab-overview": "#overview-table",
    "tab-jobs": "#jobs-table",
    "tab-events": "#events-log",
    "tab-insights": "#insights-body",
    "tab-daemon": "#targets-table",
}


class RefractApp(App[None]):
    TITLE = "Refract"
    BINDINGS: ClassVar[list[BindingType]] = [
        Binding("1", "show_tab('tab-overview')", "Overview"),
        Binding("2", "show_tab('tab-jobs')", "Jobs"),
        Binding("3", "show_tab('tab-events')", "Events"),
        Binding("4", "show_tab('tab-insights')", "Insights"),
        Binding("5", "show_tab('tab-daemon')", "Daemon"),
        Binding("q", "quit_app", "Quit"),
    ]
    CSS = "#app-status { height: 1; background: $panel; padding: 0 1; }"

    def __init__(self, client: Any = None, ops: Any = None) -> None:
        super().__init__()
        self.client = client or DaemonClient()
        self.ops = ops or DaemonOps()
        self.daemon_state = "checking"
        self.running_count: int | None = None
        self.queued_count: int | None = None
        self._job_cache: dict[str, tuple[str, str]] = {}
        self._stopping = threading.Event()
        self._watcher: threading.Thread | None = None

    def compose(self) -> ComposeResult:
        yield Header()
        yield Static("", id="app-status", markup=False)
        with TabbedContent(initial="tab-overview", id="tabs"):
            with TabPane("Overview", id="tab-overview"):
                yield OverviewPane()
            with TabPane("Jobs", id="tab-jobs"):
                yield JobsPane()
            with TabPane("Events", id="tab-events"):
                yield EventsPane()
            with TabPane("Insights", id="tab-insights"):
                yield InsightsPane()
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

    def on_tabbed_content_tab_activated(self, event: TabbedContent.TabActivated) -> None:
        if event.pane is not None and event.pane.id == "tab-insights":
            self.query_one(InsightsPane).ensure_loaded()

    def action_show_tab(self, tab_id: str) -> None:
        tabs = self.query_one("#tabs", TabbedContent)
        if tabs.active != tab_id:
            self.set_focus(None)
            tabs.active = tab_id
        selector = TAB_FOCUS_TARGETS.get(tab_id)
        if selector is not None:
            self.query_one(selector).focus()

    def remember_jobs(self, jobs: list[dict[str, Any]]) -> None:
        """Cache job agent and target metadata for Events tab lookups."""
        for job in jobs:
            job_id = str(job.get("id") or "")
            if not job_id:
                continue
            prev_agent, prev_target = self._job_cache.get(job_id, ("", ""))
            agent = str(job.get("agent") or "") or prev_agent
            target = str(job.get("target") or "") or prev_target
            self._job_cache[job_id] = (agent, target)
        while len(self._job_cache) > JOB_CACHE_LIMIT:
            self._job_cache.pop(next(iter(self._job_cache)))

    def update_live_state(self, counts: dict[str, Any], jobs: list[dict[str, Any]]) -> None:
        """Update status counts and the job metadata cache from a /live reply."""
        self.running_count = int(counts.get("running", 0))
        self.queued_count = int(counts.get("queued", 0))
        self.remember_jobs(jobs)
        self.refresh_status()

    def refresh_status(self) -> None:
        try:
            status = self.query_one("#app-status", Static)
        except Exception:  # noqa: BLE001 - widgets may not be mounted yet during startup or teardown
            return
        endpoint = None
        try:
            endpoint = self.client.endpoint()
        except (OSError, ValueError):
            pass
        where = f"{endpoint[0]}:{endpoint[1]}" if endpoint else "-"
        running = "-" if self.running_count is None else str(self.running_count)
        queued = "-" if self.queued_count is None else str(self.queued_count)
        text = (
            f"Daemon: {self.daemon_state}  Endpoint: {where}  "
            f"Running: {running}  Queued: {queued}"
        )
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
        self.query_one(OverviewPane).disconnected()
        self.query_one(JobsPane).disconnected()
        self.query_one(EventsPane).disconnected()
        self.query_one(InsightsPane).disconnected()
        self.query_one(DaemonPane).disconnected()
        self.refresh_status()

    def _on_event(self, frame: dict[str, Any]) -> None:
        job_id = str(frame.get("job_id") or "")
        agent, target = self._job_cache.get(job_id, ("", ""))
        self.query_one(EventsPane).append_event(frame, agent=agent, target=target)
        self.query_one(OverviewPane).schedule_refetch()
        jobs = self.query_one(JobsPane)
        jobs.refetch()
        if frame.get("job_id") == jobs.current_id or frame.get("kind") == "resync":
            jobs.load_detail()
        self.query_one(DaemonPane).refetch()

    def daemon_changed(self) -> None:
        """Refetch all daemon data after a connect or a daemon action."""
        self.query_one(OverviewPane).refetch()
        self.query_one(JobsPane).refetch()
        self.query_one(EventsPane).connected()
        self.query_one(InsightsPane).refetch_if_shown()
        self.query_one(DaemonPane).refetch()
        self.refresh_status()

    def action_quit_app(self) -> None:
        self._quit()

    def _quit(self) -> None:
        self._stopping.set()
        self.exit()


def run() -> int:
    RefractApp().run()
    return 0


__all__ = ["RefractApp", "run"]
