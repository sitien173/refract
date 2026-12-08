"""Fakes and helpers for the TUI Pilot tests."""

from __future__ import annotations

import threading
from collections.abc import Iterator
from typing import Any

from textual.pilot import Pilot
from textual.widgets import Static

from refract.tui.client import ApiError, DaemonUnavailable

JOB = {
    "id": "job-1",
    "state": "running",
    "agent": "worker-implement",
    "profile": "base",
    "target": "a",
    "project_root": "/p",
    "created_at": "t0",
    "updated_at": "t1",
    "prompt": "do it",
    "result": {"text": "", "error": ""},
    "pending_question": None,
}

LIVE_JOB: dict[str, Any] = {
    "id": "job-1",
    "state": "running",
    "agent": "worker-implement",
    "profile": "base",
    "target": "a",
    "model": "gpt-5",
    "project_root": "/p",
    "started_at": "t0",
    "updated_at": "t1",
    "steps": [{"title": "Inspect", "status": "done"}, {"title": "Edit", "status": "in_progress"}],
    "pending_question": False,
    "events_committed": 2,
    "latest": [{"seq": 1, "ts": 1000, "kind": "text", "text": "working"}],
}


def default_stats(days: int = 7) -> dict[str, Any]:
    return {
        "days": days,
        "work_delegated": {
            "by_agent": {},
            "by_state": {},
            "breakdown": [],
            "worker_hours": 0.0,
            "success_rate": 0.0,
            "daily": {},
        },
        "failover_saves": {
            "skipped_targets": 0,
            "retries": 0,
            "attempts_by_reason": {},
            "unknown_skipped_targets": 0,
            "unknown_attempts": 0,
        },
        "tokens": {
            "by_backend": {},
            "by_model": {},
            "by_target": {},
        },
    }


class FakeClient:
    """A daemon client that answers from memory and records each action."""

    def __init__(self) -> None:
        self.down = False
        self.jobs_list: list[dict[str, Any]] = [dict(JOB)]
        self.detail: dict[str, Any] = dict(JOB)
        self.output_events: list[dict[str, Any]] = [{"seq": 1, "kind": "text", "data": "hello"}]
        self.terminal = True
        self.targets_reply: dict[str, Any] = {"targets": [], "config": {"valid": True}}
        self.live_reply: dict[str, Any] = {
            "generated_at": "t1",
            "counts": {"queued": 0, "running": 0},
            "jobs": [],
        }
        self.stats_reply: dict[str, Any] = default_stats()
        self.stats_by_days: dict[int, dict[str, Any]] = {}
        self.event_frames: list[dict[str, Any]] = []
        self.calls: list[tuple[Any, ...]] = []
        self.errors: dict[str, ApiError] = {}

    def _check(self, name: str) -> None:
        if self.down:
            raise DaemonUnavailable("The Refract daemon is not running.")
        if name in self.errors:
            raise self.errors[name]

    def endpoint(self) -> tuple[str, int] | None:
        return None if self.down else ("127.0.0.1", 8765)

    def jobs(self, **filters: Any) -> dict[str, Any]:
        self._check("jobs")
        self.calls.append(("jobs", filters))
        return {"jobs": [dict(job) for job in self.jobs_list]}

    def job(self, job_id: str) -> dict[str, Any]:
        self._check("job")
        self.calls.append(("job", job_id))
        return dict(self.detail, id=job_id)

    def output_since(self, job_id: str, after: int) -> tuple[list[dict[str, Any]], int, bool]:
        self._check("output")
        events = [event for event in self.output_events if event["seq"] > after]
        return events, max([after] + [event["seq"] for event in events]), self.terminal

    def targets(self) -> dict[str, Any]:
        self._check("targets")
        return self.targets_reply

    def live(self) -> dict[str, Any]:
        self._check("live")
        self.calls.append(("live",))
        return {
            "generated_at": self.live_reply.get("generated_at", "t1"),
            "counts": dict(self.live_reply.get("counts") or {"queued": 0, "running": 0}),
            "jobs": [dict(job) for job in (self.live_reply.get("jobs") or [])],
        }

    def stats(self, days: int = 7) -> dict[str, Any]:
        self._check("stats")
        self.calls.append(("stats", days))
        reply = self.stats_by_days.get(days, self.stats_reply)
        return {**reply, "days": days}

    def cancel(self, job_id: str) -> dict[str, Any]:
        self._check("cancel")
        self.calls.append(("cancel", job_id))
        return {"job_id": job_id, "state": "cancelled", "success": True}

    def retry(
        self, from_job: str, target: str | None = None, fresh: bool = False
    ) -> dict[str, Any]:
        self._check("retry")
        self.calls.append(("retry", from_job, target, fresh))
        return {"job_id": "job-2", "state": "queued", "from_job": from_job}

    def answer(self, job_id: str, question_id: str, answer: str) -> dict[str, Any]:
        self._check("answer")
        self.calls.append(("answer", job_id, question_id, answer))
        return {"job_id": job_id, "state": "running", "success": True}

    def events(self, stop: threading.Event) -> Iterator[dict[str, Any]]:
        if self.down:
            raise DaemonUnavailable("The Refract daemon is not running.")
        for frame in list(self.event_frames):
            if stop.is_set():
                return
            yield frame
        stop.wait()


class FakeOps:
    """Daemon operations that record calls instead of starting processes."""

    def __init__(self) -> None:
        self.calls: list[tuple[Any, ...]] = []
        self.refuse_stop = False

    def reports(self) -> tuple[dict[str, object], dict[str, object]]:
        return {"running": True, "url": "http://127.0.0.1:8765", "pid": 42}, {
            "home_writable": True
        }

    def start(self, out: Any) -> bool:
        self.calls.append(("start",))
        out("Started the Refract daemon.")
        return True

    def stop(self, force: bool, out: Any) -> bool:
        self.calls.append(("stop", force))
        if self.refuse_stop and not force:
            out("Refused: 1 running, 0 queued job(s).")
            return False
        out("Stopped the Refract daemon.")
        return True

    def restart(self, force: bool, out: Any) -> bool:
        self.calls.append(("restart", force))
        out("Started the Refract daemon.")
        return True


async def settle(pilot: Pilot[Any], rounds: int = 4) -> None:
    """Let thread workers finish and their UI callbacks run."""
    for _ in range(rounds):
        await pilot.app.workers.wait_for_complete()
        await pilot.pause()


def text(pilot: Pilot[Any], selector: str) -> str:
    return str(pilot.app.query_one(selector, Static).render())
