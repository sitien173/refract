"""Pin each dashboard API field that `refract tui` reads.

If one of these tests fails, the TUI reads a field that the API no longer sends.
"""

from __future__ import annotations

import json
import os
import threading
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.models import ActionResult, ConfigHealth, SubmissionResult, TargetView
from refract.scheduling.asks import PendingQuestion
from refract.store.database import Database
from refract.tui.client import DaemonClient
from tests.test_dashboard_api import api_request, valid_headers

JOB_ROW = {"id", "state", "agent", "target", "project_root", "updated_at"}
JOB_DETAIL = JOB_ROW | {
    "profile",
    "created_at",
    "failure_kind",
    "prompt",
    "result",
    "pending_question",
}
TARGET_ROW = {
    "id",
    "backend",
    "model",
    "healthy",
    "breaker_state",
    "active",
    "max_concurrency",
    "cooldown_s",
}
CONFIG = {"valid", "source_path", "revision", "latest_error"}
LIVE_TOP = {"generated_at", "counts", "jobs"}
LIVE_COUNTS = {"queued", "running"}
LIVE_JOB = {
    "id",
    "state",
    "agent",
    "profile",
    "target",
    "model",
    "project_root",
    "started_at",
    "updated_at",
    "steps",
    "pending_question",
    "events_committed",
    "latest",
}
LIVE_LATEST = {"seq", "ts", "kind", "text"}


class Asks:
    def get_pending(self, job_id: str) -> PendingQuestion | None:
        return PendingQuestion(question_id="q-1", text="Proceed?")


class Runtime(SimpleNamespace):
    config_health = ConfigHealth(valid=True, source_path="/h/config.toml", revision="r1")

    def targets(self) -> list[TargetView]:
        return [
            TargetView(
                id="a",
                model="m",
                backend="codex",
                max_concurrency=2,
                active=0,
                healthy=True,
                breaker_state="closed",
                cooldown_s=0,
                probing=False,
            )
        ]

    async def cancel(self, job_id: str) -> ActionResult:
        return ActionResult(success=True, job_id=job_id, state="cancelled")

    async def submit_from_job(self, from_job: str, **_: Any) -> SubmissionResult:
        return SubmissionResult(job_id="job-2", state="queued")

    async def job_answer(self, job_id: str, answer: str, **_: Any) -> ActionResult:
        return ActionResult(success=True, job_id=job_id, state="running")


@pytest.fixture
def app(tmp_path) -> Any:
    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-1",
        project_id=project.id,
        agent="consult",
        profile="base",
        prompt="hello",
        plan_json="{}",
        session="s",
    )
    runtime = Runtime(database=db, ask_registry=Asks())
    yield Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    db.close()


@pytest.mark.asyncio
async def test_job_list_and_detail_keep_the_fields_the_tui_reads(app) -> None:
    status, body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
    assert status == 200
    assert JOB_ROW <= set(body["jobs"][0])
    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-1", method="GET")
    assert status == 200
    assert JOB_DETAIL <= set(body)
    assert {"text", "error"} <= set(body["result"])
    assert body["pending_question"] == {"question_id": "q-1", "text": "Proceed?"}


@pytest.mark.asyncio
async def test_output_page_keeps_the_cursor_fields(app) -> None:
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/output?after=0", method="GET"
    )
    assert status == 200
    assert {"events", "next", "has_more", "terminal"} <= set(body)


@pytest.mark.asyncio
async def test_targets_and_job_project_options_keep_the_fields_the_tui_reads(app) -> None:
    status, body, _ = await api_request(app, "/dashboard/api/targets", method="GET")
    assert status == 200
    assert TARGET_ROW <= set(body["targets"][0])
    assert CONFIG <= set(body["config"])
    status, body, _ = await api_request(app, "/dashboard/api/jobs?limit=1", method="GET")
    assert status == 200
    assert body["options"]["projects"] == [{"id": "p1", "root": "/p1"}]


@pytest.mark.parametrize(
    ("path", "payload", "fields"),
    [
        ("/dashboard/api/jobs/job-1/cancel", b"{}", {"job_id", "state"}),
        ("/dashboard/api/jobs", b'{"from_job": "job-1"}', {"job_id"}),
        (
            "/dashboard/api/jobs/job-1/answer",
            b'{"question_id": "q-1", "answer": "yes"}',
            {"job_id"},
        ),
    ],
    ids=["cancel", "retry", "answer"],
)
@pytest.mark.asyncio
async def test_actions_keep_the_reply_fields_the_tui_reads(app, path, payload, fields) -> None:
    status, body, _ = await api_request(app, path, headers=valid_headers(), body=payload)
    assert status == 200
    assert fields <= set(body)


@pytest.mark.asyncio
async def test_error_body_keeps_code_error_and_recovery(app) -> None:
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs", headers=valid_headers(), body=b'{"from_job": "job-1", "x": 1}'
    )
    assert status == 400
    assert {"code", "error", "recovery"} <= set(body)


@pytest.mark.asyncio
async def test_live_keeps_the_fields_the_tui_reads(tmp_path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        db.create_job(
            job_id="job-live",
            project_id=project.id,
            agent="consult",
            profile="base",
            prompt="hello",
            plan_json="{}",
            session="s",
        )
        db.start_job("job-live")
        attempt_id = db.begin_attempt("job-live", "a", "initial")
        assert attempt_id is not None
        db.update_attempt_steps(attempt_id, [{"title": "Inspect", "status": "in_progress"}])
        db.append_stream("job-live", [{"kind": "text", "ts": 1000, "data": "working"}])

        runtime = Runtime(database=db, ask_registry=Asks())
        live_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        status, body, _ = await api_request(live_app, "/dashboard/api/live", method="GET")
    finally:
        db.close()

    assert status == 200
    assert LIVE_TOP <= set(body)
    assert LIVE_COUNTS <= set(body["counts"])
    assert len(body["jobs"]) == 1
    job = body["jobs"][0]
    assert LIVE_JOB <= set(job)
    assert {"title", "status"} <= set(job["steps"][0])
    assert job["pending_question"] is True
    assert len(job["latest"]) == 1
    assert LIVE_LATEST <= set(job["latest"][0])


def test_daemon_client_live_reads_the_live_route(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-live",
        project_id=project.id,
        agent="consult",
        profile="base",
        prompt="hello",
        plan_json="{}",
        session="s",
    )
    db.start_job("job-live")
    attempt_id = db.begin_attempt("job-live", "a", "initial")
    assert attempt_id is not None
    db.update_attempt_steps(attempt_id, [{"title": "Inspect", "status": "in_progress"}])
    db.append_stream("job-live", [{"kind": "text", "ts": 1000, "data": "working"}])

    runtime = Runtime(database=db, ask_registry=Asks())
    live_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    server = uvicorn.Server(uvicorn.Config(live_app, host="127.0.0.1", port=0, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    try:
        deadline = time.monotonic() + 10
        while not server.started:
            assert time.monotonic() < deadline, "uvicorn did not start"
            time.sleep(0.02)
        port = server.servers[0].sockets[0].getsockname()[1]
        home = Path(os.environ["REFRACT_HOME"])
        home.mkdir(parents=True, exist_ok=True)
        payload = {"token": "t", "host": "127.0.0.1", "port": port, "pid": None}
        (home / "daemon.json").write_text(json.dumps(payload), encoding="utf-8")

        body = DaemonClient().live()
    finally:
        server.should_exit = True
        thread.join(10)
        db.close()

    assert LIVE_TOP <= set(body)
    assert LIVE_COUNTS <= set(body["counts"])
    assert body["counts"] == {"queued": 0, "running": 1}
    assert len(body["jobs"]) == 1
    assert LIVE_JOB <= set(body["jobs"][0])
    assert LIVE_LATEST <= set(body["jobs"][0]["latest"][0])
