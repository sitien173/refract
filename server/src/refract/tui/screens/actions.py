"""Shared job action helpers (cancel, retry, answer) for Overview and Jobs panes."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from refract.tui.client import ApiError, DaemonUnavailable
from refract.tui.screens import PromptScreen

SELECT_JOB_FIRST = "Select a job first."
NO_PENDING_QUESTION = "This job has no pending question."


def run_job_action(
    client: Any,
    action: str,
    job_id: str,
    question_id: str = "",
    text: str = "",
) -> str | None:
    """Execute cancel, retry, or answer against the daemon.

    Returns the user message to display, or None when the daemon is unavailable.
    """
    try:
        if action == "cancel":
            reply = client.cancel(job_id)
            return f"Cancel sent for job {job_id}. State: {reply.get('state', 'unknown')}."
        if action == "retry":
            reply = client.retry(job_id)
            return f"Retried job {job_id} as job {reply.get('job_id')}."
        if action == "answer":
            client.answer(job_id, question_id, text)
            return f"Answer sent for job {job_id}."
        raise ValueError(f"Unknown job action: {action}")
    except DaemonUnavailable:
        return None
    except ApiError as exc:
        done = exc.describe()
        if exc.code == "invalid_state":
            done += " Refetching the job."
        return done


def open_answer_prompt(
    app: Any,
    question: dict[str, Any],
    on_submit: Callable[[str, str], object],
) -> None:
    """Open PromptScreen for a pending question and pass (question_id, text) on submit."""
    question_id = str(question.get("question_id"))

    def submit_answer(text: str | None) -> None:
        if text:
            on_submit(question_id, text)

    app.push_screen(PromptScreen(f"Answer: {question.get('text')}"), submit_answer)


__all__ = [
    "NO_PENDING_QUESTION",
    "SELECT_JOB_FIRST",
    "open_answer_prompt",
    "run_job_action",
]
