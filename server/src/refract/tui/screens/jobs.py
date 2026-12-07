"""Jobs tab: job list, filters, detail, live transcript, and job actions."""

from __future__ import annotations

import json
from typing import Any, ClassVar

from textual import work
from textual.app import ComposeResult
from textual.binding import Binding, BindingType
from textual.containers import Horizontal, Vertical
from textual.timer import Timer
from textual.widgets import DataTable, Input, RichLog, Static

from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens import PromptScreen

FILTER_KEYS = ("state", "project", "agent", "target")
POLL_S = 1.0
DOWN = "The Refract daemon is not running. Start it on the Daemon tab."
DISCONNECTED = "Disconnected from the daemon. The data on screen is the last data received."


def parse_filter(text: str) -> dict[str, str]:
    """Read `key=value` tokens for state, project, agent, and target. Other words go to q."""
    filters: dict[str, str] = {}
    words = []
    for token in text.split():
        key, sep, value = token.partition("=")
        if sep and key in FILTER_KEYS:
            filters[key] = value
        else:
            words.append(token)
    if words:
        filters["q"] = " ".join(words)
    return filters


def _event_text(event: dict[str, Any]) -> str:
    data = event.get("data")
    body = data if isinstance(data, str) else json.dumps(data, ensure_ascii=False)
    return f"{event.get('kind', '')}: {body}"


class JobsPane(Vertical):
    BINDINGS: ClassVar[list[BindingType]] = [
        Binding("x", "cancel_job", "Cancel"),
        Binding("t", "retry_job", "Retry"),
        Binding("a", "answer_job", "Answer"),
        Binding("f", "refetch", "Refresh"),
    ]
    DEFAULT_CSS = """
    JobsPane > Horizontal { height: 1fr; }
    #jobs-table { width: 1fr; }
    #job-side { width: 1fr; }
    #job-detail { height: auto; max-height: 50%; }
    #jobs-notice, #jobs-message { height: auto; }
    """

    def __init__(self) -> None:
        super().__init__(id="jobs-pane")
        self.jobs: list[dict[str, Any]] = []
        self.detail: dict[str, Any] | None = None
        self.current_id: str | None = None
        self.after = 0
        self.timer: Timer | None = None
        self.loaded = False

    def compose(self) -> ComposeResult:
        yield Static("", id="jobs-notice", markup=False)
        yield Input(
            placeholder="Filter: state=running agent=worker-implement or text", id="jobs-filter"
        )
        with Horizontal():
            yield DataTable(id="jobs-table", cursor_type="row")
            with Vertical(id="job-side"):
                yield Static("Select a job.", id="job-detail", markup=False)
                yield RichLog(id="job-transcript", markup=False, highlight=False, wrap=True)
        yield Static("", id="jobs-message", markup=False)

    def on_mount(self) -> None:
        columns = ("ID", "State", "Agent", "Target", "Project", "Updated")
        self.query_one("#jobs-table", DataTable).add_columns(*columns)
        self.refetch()

    @property
    def client(self) -> Any:
        return self.app.client  # type: ignore[attr-defined]

    def message(self, text: str) -> None:
        self.query_one("#jobs-message", Static).update(text)

    def notice(self, text: str) -> None:
        self.query_one("#jobs-notice", Static).update(text)

    def action_refetch(self) -> None:
        self.refetch()

    def on_input_submitted(self, event: Input.Submitted) -> None:
        if event.input.id == "jobs-filter":
            event.stop()
            self.refetch()

    @work(thread=True, exclusive=True, group="jobs-list")
    def refetch(self) -> None:
        text = self.app.call_from_thread(lambda: self.query_one("#jobs-filter", Input).value)
        filters = parse_filter(text)
        try:
            data = self.client.jobs(**filters)
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
        except ApiError as exc:
            self.app.call_from_thread(self.message, exc.describe())
        else:
            self.app.call_from_thread(self._show_jobs, data.get("jobs") or [])

    def disconnected(self) -> None:
        self.notice(DISCONNECTED if self.loaded else DOWN)

    def _show_jobs(self, jobs: list[dict[str, Any]]) -> None:
        self.loaded = True
        self.notice("")
        self.jobs = jobs
        table = self.query_one("#jobs-table", DataTable)
        table.clear()
        for job in jobs:
            table.add_row(
                str(job.get("id", ""))[:12],
                job.get("state", ""),
                job.get("agent", ""),
                job.get("target") or "",
                job.get("project_root") or "",
                job.get("updated_at") or "",
                key=str(job.get("id")),
            )
        if self.current_id is not None:
            ids = [str(job.get("id")) for job in jobs]
            if self.current_id in ids:
                table.move_cursor(row=ids.index(self.current_id))

    def on_data_table_row_highlighted(self, event: DataTable.RowHighlighted) -> None:
        job_id = event.row_key.value
        if job_id and job_id != self.current_id:
            self.open_job(job_id)

    def open_job(self, job_id: str) -> None:
        self.current_id = job_id
        self.after = 0
        self.detail = None
        self._stop_polling()
        self.query_one("#job-transcript", RichLog).clear()
        self.load_detail()

    def _stop_polling(self) -> None:
        if self.timer is not None:
            self.timer.stop()
            self.timer = None

    @work(thread=True, exclusive=True, group="job-detail")
    def load_detail(self) -> None:
        job_id, after = self.current_id, self.after
        if job_id is None:
            return
        try:
            job = self.client.job(job_id)
            events, after, terminal = self.client.output_since(job_id, after)
        except DaemonUnavailable:
            self.app.call_from_thread(self._detail_failed, None)
        except ApiError as exc:
            self.app.call_from_thread(self._detail_failed, exc)
        else:
            self.app.call_from_thread(self._show_detail, job_id, job, events, after, terminal)

    def _detail_failed(self, exc: ApiError | None) -> None:
        self._stop_polling()
        if exc is None:
            self.disconnected()
        else:
            self.message(exc.describe())

    def _show_detail(
        self,
        job_id: str,
        job: dict[str, Any],
        events: list[dict[str, Any]],
        after: int,
        terminal: bool,
    ) -> None:
        if job_id != self.current_id:
            return
        self.detail = job
        self.after = after
        result = job.get("result") or {}
        question = job.get("pending_question")
        lines = [
            f"Job {job.get('id')}  state {job.get('state')}",
            (
                f"Agent {job.get('agent')}  profile {job.get('profile')}  "
                f"target {job.get('target') or '-'}"
            ),
            f"Project {job.get('project_root') or '-'}",
            f"Created {job.get('created_at')}  updated {job.get('updated_at')}",
        ]
        if job.get("failure_kind"):
            lines.append(f"Failure kind: {job['failure_kind']}")
        if result.get("error"):
            lines.append(f"Error: {result['error']}")
        if question:
            lines.append(f"Question: {question.get('text')}  Press a to answer.")
        lines.append(f"Prompt: {str(job.get('prompt') or '')[:400]}")
        if result.get("text"):
            lines.append(f"Result: {str(result['text'])[:800]}")
        self.query_one("#job-detail", Static).update("\n".join(lines))
        log = self.query_one("#job-transcript", RichLog)
        for event in events:
            log.write(_event_text(event))
        if terminal:
            self._stop_polling()
        elif self.timer is None:
            self.timer = self.set_interval(POLL_S, self.load_detail)

    def action_cancel_job(self) -> None:
        if self.current_id is None:
            self.message("Select a job first.")
            return
        self._act("cancel", self.current_id)

    def action_retry_job(self) -> None:
        if self.current_id is None:
            self.message("Select a job first.")
            return
        self._act("retry", self.current_id)

    def action_answer_job(self) -> None:
        question = (self.detail or {}).get("pending_question")
        if self.current_id is None or not question:
            self.message("This job has no pending question.")
            return
        job_id, question_id = self.current_id, str(question.get("question_id"))

        def submit_answer(text: str | None) -> None:
            if text:
                self._act("answer", job_id, question_id, text)

        self.app.push_screen(PromptScreen(f"Answer: {question.get('text')}"), submit_answer)

    @work(thread=True, group="job-actions")
    def _act(self, action: str, job_id: str, question_id: str = "", text: str = "") -> None:
        try:
            if action == "cancel":
                reply = self.client.cancel(job_id)
                done = f"Cancel sent for job {job_id}. State: {reply.get('state', 'unknown')}."
            elif action == "retry":
                reply = self.client.retry(job_id)
                done = f"Retried job {job_id} as job {reply.get('job_id')}."
            else:
                self.client.answer(job_id, question_id, text)
                done = f"Answer sent for job {job_id}."
        except DaemonUnavailable:
            self.app.call_from_thread(self.disconnected)
            return
        except ApiError as exc:
            done = exc.describe()
            if exc.code == "invalid_state":
                done += " Refetching the job."
        self.app.call_from_thread(self._acted, done)

    def _acted(self, text: str) -> None:
        self.message(text)
        self.refetch()
        if self.current_id is not None:
            self.load_detail()


__all__ = ["JobsPane", "parse_filter"]
