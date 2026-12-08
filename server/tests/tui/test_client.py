"""DaemonClient against the real dashboard routes served on a loopback port."""

from __future__ import annotations

import json
import os
import threading
import time
from collections.abc import Iterator
from pathlib import Path
from types import SimpleNamespace

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.models import ActionResult
from refract.store.database import Database
from refract.tui.client import ApiError, DaemonClient, DaemonUnavailable


class Runtime(SimpleNamespace):
    async def cancel(self, job_id: str) -> ActionResult:
        self.cancelled.append(job_id)
        return ActionResult(success=True, job_id=job_id, state="cancelled")


def write_daemon_file(port: int) -> None:
    home = Path(os.environ["REFRACT_HOME"])
    home.mkdir(parents=True, exist_ok=True)
    payload = {"token": "t", "host": "127.0.0.1", "port": port, "pid": None}
    (home / "daemon.json").write_text(json.dumps(payload), encoding="utf-8")


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Runtime]:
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
    asks = SimpleNamespace(get_pending=lambda _job_id: None)
    runtime = Runtime(database=db, ask_registry=asks, cancelled=[])
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    deadline = time.monotonic() + 10
    while not server.started:
        assert time.monotonic() < deadline, "uvicorn did not start"
        time.sleep(0.02)
    write_daemon_file(server.servers[0].sockets[0].getsockname()[1])
    try:
        yield runtime
    finally:
        server.should_exit = True
        thread.join(10)
        db.close()


def test_reads_jobs_from_the_daemon(daemon: Runtime) -> None:
    client = DaemonClient()
    assert [job["id"] for job in client.jobs()["jobs"]] == ["job-1"]
    assert client.jobs(state="succeeded")["jobs"] == []
    assert client.job("job-1")["prompt"] == "hello"


def test_reads_live_jobs_from_the_daemon(daemon: Runtime) -> None:
    db = daemon.database
    db.start_job("job-1")
    attempt_id = db.begin_attempt("job-1", "a", "initial")
    assert attempt_id is not None
    db.update_attempt_steps(attempt_id, [{"title": "Inspect", "status": "in_progress"}])
    db.append_stream("job-1", [{"kind": "text", "ts": 1000, "data": "working"}])
    db.create_job(
        job_id="job-2",
        project_id="p1",
        agent="consult",
        profile="base",
        prompt="queued",
        plan_json="{}",
        session="s",
    )

    body = DaemonClient().live()
    assert body.get("counts") == {"queued": 1, "running": 1}
    jobs = body.get("jobs") or []
    assert len(jobs) == 1
    assert jobs[0]["id"] == "job-1"
    assert jobs[0]["steps"] == [{"title": "Inspect", "status": "in_progress"}]
    assert jobs[0]["latest"][0]["kind"] == "text"
    assert jobs[0]["latest"][0]["text"] == "working"
    assert jobs[0]["pending_question"] is False


def test_post_with_dashboard_headers_passes_the_csrf_check(daemon: Runtime) -> None:
    reply = DaemonClient().cancel("job-1")
    assert reply == {"job_id": "job-1", "state": "cancelled", "success": True}
    assert daemon.cancelled == ["job-1"]


def test_origin_mismatch_is_rejected_with_403(daemon: Runtime) -> None:
    class WrongOrigin(DaemonClient):
        def origin(self) -> str:
            return "http://127.0.0.1:1"

    with pytest.raises(ApiError) as raised:
        WrongOrigin().cancel("job-1")
    assert (raised.value.status, raised.value.code) == (403, "csrf_rejected")
    assert daemon.cancelled == []


def test_unknown_job_raises_api_error_with_code(daemon: Runtime) -> None:
    with pytest.raises(ApiError) as raised:
        DaemonClient().job("missing-job")
    assert (raised.value.status, raised.value.code) == (404, "unknown_job")
    assert raised.value.describe() == "unknown_job: Job not found"


def test_missing_daemon_file_means_unavailable() -> None:
    client = DaemonClient()
    assert client.endpoint() is None
    with pytest.raises(DaemonUnavailable):
        client.jobs()


def test_closed_port_means_unavailable(daemon: Runtime) -> None:
    write_daemon_file(1)
    with pytest.raises(DaemonUnavailable):
        DaemonClient().targets()


def test_events_yield_data_frames_and_stop_on_request(monkeypatch: pytest.MonkeyPatch) -> None:
    stop = threading.Event()
    lines = [
        b": ping\n",
        b'data: {"job_id":"j","kind":"state"}\n',
        b"\n",
        b"data: not json\n",
        b'data: {"job_id":"k","kind":"output"}\n',
    ]

    class Response:
        def __enter__(self) -> Iterator[bytes]:
            return iter(lines)

        def __exit__(self, *_: object) -> None:
            return None

    monkeypatch.setattr(DaemonClient, "_open", lambda *_args, **_kwargs: Response())
    frames = DaemonClient().events(stop)
    assert next(frames) == {"job_id": "j", "kind": "state"}
    stop.set()
    assert list(frames) == []


def test_events_turn_a_dropped_stream_into_unavailable(monkeypatch: pytest.MonkeyPatch) -> None:
    class Response:
        def __enter__(self) -> Iterator[bytes]:
            raise ConnectionResetError("reset")

        def __exit__(self, *_: object) -> None:
            return None

    monkeypatch.setattr(DaemonClient, "_open", lambda *_args, **_kwargs: Response())
    with pytest.raises(DaemonUnavailable):
        list(DaemonClient().events(threading.Event()))
