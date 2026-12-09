"""Events tab: live ring buffer of SSE frames received since the TUI connected."""

from __future__ import annotations

from datetime import datetime
from typing import Any

from textual.app import ComposeResult
from textual.containers import Vertical
from textual.widgets import RichLog, Static

from refract.tui.screens.jobs import DISCONNECTED, DOWN

MAX_LINES = 1000


def format_event_line(
    frame: dict[str, Any],
    *,
    agent: str = "",
    target: str = "",
    now: datetime | None = None,
) -> str:
    """Format one SSE frame with local receive time HH:MM:SS and cached metadata."""
    ts = (now or datetime.now()).strftime("%H:%M:%S")
    kind = str(frame.get("kind") or "")
    if kind == "resync":
        return f"{ts}  resync  Event stream resynced."
    raw_id = str(frame.get("job_id") or "")
    job_id = raw_id[:12] if raw_id else "-"
    kind_text = kind or "-"
    agent_text = agent or "-"
    target_text = target or "-"
    return f"{ts}  {kind_text}  {job_id}  {agent_text}  {target_text}"


class EventsPane(Vertical):
    DEFAULT_CSS = """
    #events-notice { height: auto; }
    #events-log { height: 1fr; }
    """

    def __init__(self) -> None:
        super().__init__(id="events-pane")
        self.seen_connection = False

    def compose(self) -> ComposeResult:
        yield Static("", id="events-notice", markup=False)
        yield RichLog(
            id="events-log",
            max_lines=MAX_LINES,
            markup=False,
            highlight=False,
            wrap=False,
        )

    def notice(self, text: str) -> None:
        self.query_one("#events-notice", Static).update(text)

    def connected(self) -> None:
        self.seen_connection = True
        self.notice("")

    def disconnected(self) -> None:
        self.notice(DISCONNECTED if self.seen_connection else DOWN)

    def append_event(
        self,
        frame: dict[str, Any],
        *,
        agent: str = "",
        target: str = "",
        now: datetime | None = None,
    ) -> None:
        line = format_event_line(frame, agent=agent, target=target, now=now)
        self.query_one("#events-log", RichLog).write(line)


__all__ = ["MAX_LINES", "EventsPane", "format_event_line"]
