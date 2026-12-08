"""Insights tab: usage analytics, failover saves, and token breakdowns from /stats."""

from __future__ import annotations

from typing import Any, ClassVar

from textual import work
from textual.app import ComposeResult
from textual.binding import Binding, BindingType
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.widgets import DataTable, Select, Static

from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens.jobs import DISCONNECTED, DOWN

DAY_OPTIONS: tuple[tuple[str, int], ...] = (
    ("1 day", 1),
    ("7 days", 7),
    ("30 days", 30),
    ("365 days", 365),
)
DEFAULT_DAYS = 7
TOKEN_COLUMNS = ("Input", "Output", "Cache read", "Cache write", "Jobs", "Cache hit")
TOKEN_TABLES: tuple[tuple[str, str, str], ...] = (
    ("#insights-tokens-backend", "Backend", "by_backend"),
    ("#insights-tokens-model", "Model", "by_model"),
    ("#insights-tokens-target", "Target", "by_target"),
)


def _format_counts(counts: dict[str, int]) -> str:
    if not counts:
        return "-"
    return ", ".join(f"{key}={counts[key]}" for key in sorted(counts))


def _format_summary(days: int, data: dict[str, Any]) -> str:
    work = data.get("work_delegated") or {}
    failover = data.get("failover_saves") or {}
    success_rate = float(work.get("success_rate") or 0.0) * 100.0
    worker_hours = float(work.get("worker_hours") or 0.0)
    by_state = work.get("by_state") or {}
    by_agent = work.get("by_agent") or {}

    lines = [
        (
            f"Window: {days} day(s)  Success rate: {success_rate:.1f}%  "
            f"Worker hours: {worker_hours:.2f}"
        ),
        f"Jobs by state: {_format_counts(by_state)}",
    ]
    if by_agent:
        lines.append("Jobs by agent:")
        for agent in sorted(by_agent):
            states = by_agent[agent] or {}
            total = sum(int(count) for count in states.values())
            lines.append(f"  {agent}: {total} ({_format_counts(states)})")
    else:
        lines.append("Jobs by agent: -")
    lines.append(
        "Failover saves: "
        f"skipped targets {failover.get('skipped_targets', 0)}, "
        f"retries {failover.get('retries', 0)}"
    )
    lines.append(
        f"Attempts by reason: {_format_counts(failover.get('attempts_by_reason') or {})}"
    )
    return "\n".join(lines)


class InsightsPane(Vertical):
    BINDINGS: ClassVar[list[BindingType]] = [Binding("r", "refetch", "Refresh")]
    DEFAULT_CSS = """
    #insights-notice, #insights-controls, #insights-summary, .insights-heading { height: auto; }
    #insights-days { width: 24; }
    #insights-body { height: 1fr; }
    #insights-tokens-backend, #insights-tokens-model, #insights-tokens-target {
        height: auto;
        max-height: 12;
    }
    """

    def __init__(self) -> None:
        super().__init__(id="insights-pane")
        self.days = DEFAULT_DAYS
        self.shown = False
        self.loaded = False

    def compose(self) -> ComposeResult:
        yield Static("", id="insights-notice", markup=False)
        with Horizontal(id="insights-controls"):
            yield Select(DAY_OPTIONS, value=DEFAULT_DAYS, allow_blank=False, id="insights-days")
        with VerticalScroll(id="insights-body"):
            yield Static("", id="insights-summary", markup=False)
            yield Static("Tokens by backend", classes="insights-heading", markup=False)
            yield DataTable(id="insights-tokens-backend", cursor_type="row")
            yield Static("Tokens by model", classes="insights-heading", markup=False)
            yield DataTable(id="insights-tokens-model", cursor_type="row")
            yield Static("Tokens by target", classes="insights-heading", markup=False)
            yield DataTable(id="insights-tokens-target", cursor_type="row")

    def on_mount(self) -> None:
        for selector, first_col, _key in TOKEN_TABLES:
            self.query_one(selector, DataTable).add_columns(first_col, *TOKEN_COLUMNS)

    @property
    def client(self) -> Any:
        return self.app.client  # type: ignore[attr-defined]

    def notice(self, text: str) -> None:
        self.query_one("#insights-notice", Static).update(text)

    def ensure_loaded(self) -> None:
        if not self.shown:
            self.shown = True
            self.refetch()

    def refetch_if_shown(self) -> None:
        if self.shown:
            self.refetch()

    def on_select_changed(self, event: Select.Changed) -> None:
        if event.select.id != "insights-days":
            return
        if not isinstance(event.value, int) or event.value == self.days:
            return
        self.days = event.value
        self.shown = True
        self.refetch()

    def action_refetch(self) -> None:
        self.shown = True
        self.refetch()

    @work(thread=True, exclusive=True, group="insights-stats")
    def refetch(self) -> None:
        days = self.days
        try:
            data = self.client.stats(days)
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
        except ApiError as exc:
            self.app.call_from_thread(self.notice, exc.describe())
        else:
            self.app.call_from_thread(self._show_stats, days, data)

    def disconnected(self) -> None:
        self.notice(DISCONNECTED if self.loaded else DOWN)

    def _show_stats(self, days: int, data: dict[str, Any]) -> None:
        if days != self.days:
            return
        self.loaded = True
        self.notice("")
        self.query_one("#insights-summary", Static).update(_format_summary(days, data))
        tokens = data.get("tokens") or {}
        for selector, _first_col, key in TOKEN_TABLES:
            self._fill_token_table(selector, tokens.get(key) or {})

    def _fill_token_table(self, selector: str, entries: dict[str, dict[str, Any]]) -> None:
        table = self.query_one(selector, DataTable)
        table.clear()
        for name in sorted(entries):
            item = entries[name] or {}
            ratio = float(item.get("cache_hit_ratio") or 0.0) * 100.0
            table.add_row(
                str(name),
                str(item.get("input", 0)),
                str(item.get("output", 0)),
                str(item.get("cache_read", 0)),
                str(item.get("cache_write", 0)),
                str(item.get("jobs", 0)),
                f"{ratio:.1f}%",
                key=str(name),
            )


__all__ = ["DAY_OPTIONS", "DEFAULT_DAYS", "InsightsPane"]
