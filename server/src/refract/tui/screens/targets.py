"""Targets tab: target health and the daemon config state."""

from __future__ import annotations

from typing import Any

from textual import work
from textual.app import ComposeResult
from textual.containers import Vertical
from textual.widgets import DataTable, Static

from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens.jobs import DISCONNECTED, DOWN

REFRESH_S = 10.0


class TargetsPane(Vertical):
    DEFAULT_CSS = "#targets-notice, #targets-config { height: auto; }"

    def __init__(self) -> None:
        super().__init__(id="targets-pane")
        self.loaded = False

    def compose(self) -> ComposeResult:
        yield Static("", id="targets-notice", markup=False)
        yield Static("", id="targets-config", markup=False)
        yield DataTable(id="targets-table", cursor_type="row")

    def on_mount(self) -> None:
        self.query_one("#targets-table", DataTable).add_columns(
            "ID", "Backend", "Model", "Healthy", "Breaker", "Active", "Cooldown s"
        )
        self.refetch()
        self.set_interval(REFRESH_S, self.refetch)

    @work(thread=True, exclusive=True, group="targets")
    def refetch(self) -> None:
        try:
            data = self.app.client.targets()  # type: ignore[attr-defined]
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
        except ApiError as exc:
            notice = self.query_one("#targets-notice", Static)
            self.app.call_from_thread(notice.update, exc.describe())
        else:
            self.app.call_from_thread(self._show, data)

    def disconnected(self) -> None:
        self.query_one("#targets-notice", Static).update(DISCONNECTED if self.loaded else DOWN)

    def _show(self, data: dict[str, Any]) -> None:
        self.loaded = True
        self.query_one("#targets-notice", Static).update("")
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


__all__ = ["TargetsPane"]
