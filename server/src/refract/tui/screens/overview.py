"""Overview tab: live table of running workers, steps, latest output, and job actions."""

from __future__ import annotations

from typing import Any, ClassVar

from textual import work
from textual.app import ComposeResult
from textual.binding import Binding, BindingType
from textual.containers import Vertical, VerticalScroll
from textual.timer import Timer
from textual.widgets import DataTable, Static, TabbedContent

from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens.actions import (
    NO_PENDING_QUESTION,
    SELECT_JOB_FIRST,
    open_answer_prompt,
    run_job_action,
)
from refract.tui.screens.jobs import DISCONNECTED, DOWN, JobsPane

MERGE_S = 0.5
POLL_S = 2.0
COLUMNS = ("ID", "Agent", "Target", "Model", "Steps", "Question", "Started")


def _format_steps_cell(steps: list[dict[str, Any]] | None) -> str:
    if not steps:
        return "-"
    done = sum(1 for step in steps if step.get("status") == "done")
    return f"{done}/{len(steps)}"


def _format_detail(job: dict[str, Any] | None) -> str:
    if job is None:
        return ""
    lines = [f"Project: {job.get('project_root') or '-'}"]
    steps = job.get("steps") or []
    if steps:
        lines.append("Steps:")
        for step in steps:
            lines.append(f"  [{step.get('status', '')}] {step.get('title', '')}")
    else:
        lines.append("Steps: -")
    latest = job.get("latest") or []
    if latest:
        lines.append("Latest:")
        for entry in latest:
            lines.append(f"  {entry.get('kind', '')}: {entry.get('text', '')}")
    else:
        lines.append("Latest: -")
    return "\n".join(lines)


class OverviewPane(Vertical):
    BINDINGS: ClassVar[list[BindingType]] = [
        Binding("x", "cancel_job", "Cancel"),
        Binding("t", "retry_job", "Retry"),
        Binding("a", "answer_job", "Answer"),
        Binding("enter", "open_selected", "Open"),
    ]
    DEFAULT_CSS = """
    #overview-notice, #overview-summary, #overview-message { height: auto; }
    #overview-table { height: 1fr; }
    #overview-detail-scroll { height: 1fr; max-height: 50%; }
    #overview-detail { height: auto; }
    """

    def __init__(self) -> None:
        super().__init__(id="overview-pane")
        self.jobs: list[dict[str, Any]] = []
        self._jobs_by_id: dict[str, dict[str, Any]] = {}
        self.current_id: str | None = None
        self.loaded = False
        self.poll_timer: Timer | None = None
        self._merge_timer: Timer | None = None
        self._in_flight = False
        self._refetch_pending = False
        self._unmounted = False

    def compose(self) -> ComposeResult:
        yield Static("", id="overview-notice", markup=False)
        yield Static("", id="overview-summary", markup=False)
        yield DataTable(id="overview-table", cursor_type="row")
        with VerticalScroll(id="overview-detail-scroll"):
            yield Static("", id="overview-detail", markup=False)
        yield Static("", id="overview-message", markup=False)

    def on_mount(self) -> None:
        self.query_one("#overview-table", DataTable).add_columns(*COLUMNS)
        self.refetch()

    def on_unmount(self) -> None:
        self._unmounted = True
        self._stop_polling()
        self._stop_merge_timer()

    @property
    def client(self) -> Any:
        return self.app.client  # type: ignore[attr-defined]

    def notice(self, text: str) -> None:
        self.query_one("#overview-notice", Static).update(text)

    def message(self, text: str) -> None:
        self.query_one("#overview-message", Static).update(text)

    def _stop_polling(self) -> None:
        if self.poll_timer is not None:
            self.poll_timer.stop()
            self.poll_timer = None

    def _stop_merge_timer(self) -> None:
        if self._merge_timer is not None:
            self._merge_timer.stop()
            self._merge_timer = None

    def schedule_refetch(self) -> None:
        """Coalesce SSE-triggered /live fetches within MERGE_S into one request."""
        if self._unmounted:
            return
        if self._merge_timer is None:
            self._merge_timer = self.set_timer(MERGE_S, self._run_merged_refetch)

    def _run_merged_refetch(self) -> None:
        self._merge_timer = None
        self.refetch()

    def refetch(self) -> None:
        if self._unmounted:
            return
        self._stop_merge_timer()
        if self._in_flight:
            self._refetch_pending = True
            return
        self._in_flight = True
        self._refetch_pending = False
        self._fetch_live()

    @work(thread=True, group="overview-live")
    def _fetch_live(self) -> None:
        data: dict[str, Any] | None = None
        error: ApiError | DaemonUnavailable | None = None
        try:
            data = self.client.live()
        except (DaemonUnavailable, ApiError) as exc:
            error = exc
        try:
            self.app.call_from_thread(self._finish_fetch, data, error)
        except RuntimeError:
            self._in_flight = False

    def _finish_fetch(
        self,
        data: dict[str, Any] | None,
        error: ApiError | DaemonUnavailable | None,
    ) -> None:
        self._in_flight = False
        if self._unmounted:
            return
        if isinstance(error, DaemonUnavailable):
            self.disconnected()
        elif isinstance(error, ApiError):
            self.notice(error.describe())
        elif data is not None:
            self._show_live(data)
        if self._refetch_pending:
            self._refetch_pending = False
            self.refetch()

    def disconnected(self) -> None:
        self._stop_polling()
        self.notice(DISCONNECTED if self.loaded else DOWN)

    def _selected_job(self) -> dict[str, Any] | None:
        if self.current_id is None:
            return None
        return self._jobs_by_id.get(self.current_id)

    def _update_detail(self) -> None:
        self.query_one("#overview-detail", Static).update(_format_detail(self._selected_job()))

    def _show_live(self, data: dict[str, Any]) -> None:
        self.loaded = True
        self.notice("")
        counts = data.get("counts") or {}
        jobs: list[dict[str, Any]] = list(data.get("jobs") or [])
        running = int(counts.get("running", 0))

        old_ids = [str(job.get("id")) for job in self.jobs]
        selected_id = self.current_id
        selected_idx = old_ids.index(selected_id) if selected_id in old_ids else None

        self.jobs = jobs
        self._jobs_by_id = {str(job.get("id")): job for job in jobs}

        if not jobs and running == 0:
            summary = "No running jobs."
        elif running > len(jobs):
            summary = f"{len(jobs)} of {running} running"
        else:
            summary = ""
        self.query_one("#overview-summary", Static).update(summary)

        table = self.query_one("#overview-table", DataTable)
        new_ids = [str(job.get("id")) for job in jobs]
        with table.prevent(DataTable.RowHighlighted):
            table.clear()
            for job in jobs:
                table.add_row(
                    str(job.get("id", ""))[:12],
                    str(job.get("agent") or ""),
                    str(job.get("target") or ""),
                    str(job.get("model") or ""),
                    _format_steps_cell(job.get("steps")),
                    "yes" if job.get("pending_question") else "",
                    str(job.get("started_at") or ""),
                    key=str(job.get("id")),
                )
            if not new_ids:
                self.current_id = None
            elif selected_id in new_ids:
                target_idx = new_ids.index(selected_id)
                table.move_cursor(row=target_idx)
                self.current_id = selected_id
            elif selected_idx is not None:
                target_idx = min(selected_idx, len(new_ids) - 1)
                table.move_cursor(row=target_idx)
                self.current_id = new_ids[target_idx]
            else:
                table.move_cursor(row=0)
                self.current_id = new_ids[0]

        self._update_detail()

        if running > 0 or bool(jobs):
            if self.poll_timer is None and not self._unmounted:
                self.poll_timer = self.set_interval(POLL_S, self.refetch)
        else:
            self._stop_polling()

        updater = getattr(self.app, "update_live_state", None)
        if callable(updater):
            updater(counts, jobs)

    def on_data_table_row_highlighted(self, event: DataTable.RowHighlighted) -> None:
        if event.data_table.id != "overview-table":
            return
        job_id = event.row_key.value
        if job_id and job_id in self._jobs_by_id:
            self.current_id = job_id
            self._update_detail()

    def on_data_table_row_selected(self, event: DataTable.RowSelected) -> None:
        if event.data_table.id != "overview-table":
            return
        event.stop()
        self._open_in_jobs(event.row_key.value)

    def action_open_selected(self) -> None:
        self._open_in_jobs(self.current_id)

    def _open_in_jobs(self, job_id: str | None) -> None:
        if job_id is None:
            self.message(SELECT_JOB_FIRST)
            return
        self.app.set_focus(None)
        self.app.query_one("#tabs", TabbedContent).active = "tab-jobs"
        jobs_pane = self.app.query_one(JobsPane)
        jobs_pane.open_job(job_id)
        jobs_pane.query_one("#jobs-table", DataTable).focus()

    def action_cancel_job(self) -> None:
        if self.current_id is None:
            self.message(SELECT_JOB_FIRST)
            return
        self._act("cancel", self.current_id)

    def action_retry_job(self) -> None:
        if self.current_id is None:
            self.message(SELECT_JOB_FIRST)
            return
        self._act("retry", self.current_id)

    def action_answer_job(self) -> None:
        job = self._selected_job()
        if self.current_id is None or job is None or not job.get("pending_question"):
            self.message(NO_PENDING_QUESTION)
            return
        self._fetch_question(self.current_id)

    @work(thread=True, exclusive=True, group="overview-answer")
    def _fetch_question(self, job_id: str) -> None:
        try:
            detail = self.client.job(job_id)
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
            return
        except ApiError as exc:
            self.app.call_from_thread(self.message, exc.describe())
            return
        self.app.call_from_thread(self._prompt_question, job_id, detail.get("pending_question"))

    def _prompt_question(self, job_id: str, question: dict[str, Any] | None) -> None:
        if not question or not question.get("question_id"):
            self.message(NO_PENDING_QUESTION)
            self.refetch()
            return
        open_answer_prompt(
            self.app,
            question,
            lambda question_id, text: self._act("answer", job_id, question_id, text),
        )

    @work(thread=True, group="overview-actions")
    def _act(self, action: str, job_id: str, question_id: str = "", text: str = "") -> None:
        done = run_job_action(self.client, action, job_id, question_id, text)
        if done is None:
            self.app.call_from_thread(self.disconnected)
            return
        self.app.call_from_thread(self._acted, done)

    def _acted(self, text: str) -> None:
        self.message(text)
        self.refetch()


__all__ = ["MERGE_S", "POLL_S", "OverviewPane"]
