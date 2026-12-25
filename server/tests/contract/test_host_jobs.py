"""Contract tests for host jobs: open_host_job, close_host_job, the token file, the lease, and the guards."""

from __future__ import annotations

import asyncio
import json
import os
import stat
import time
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace

import pytest
from starlette.applications import Starlette

import refract.runtime as runtime_module
from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.config import load_config
from refract.runtime import Runtime
from refract.scheduling.asks import NO_ANSWER_TEXT, AskAuthError
from tests import test_server
from tests.orchestration_helpers import FakeDrivers
from tests.test_dashboard_api import api_request, valid_headers
from tests.test_server import _connected_client

pytestmark = pytest.mark.python_only  # runs the Python runtime in process

_CONFIG = """schema_version = 4

[daemon]
default_profile = "balanced"
max_jobs = 1

[[targets]]
id = "a"
backend = "claude"
model = "sonnet"

[[targets]]
id = "b"
backend = "codex"
model = "gpt-x"

[profiles.balanced]
advise = ["a", "b"]
review = ["a", "b"]
worker = ["a", "b"]
general = ["a", "b"]
"""
PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]
CANCEL_ACTION = "Stop the sub-agent in the host, then call close_host_job with state=cancelled."


class Clock:
    def __init__(self) -> None:
        self.now = 1000.0

    def __call__(self) -> float:
        return self.now


@asynccontextmanager
async def _env(tmp_path: Path, monkeypatch):
    monkeypatch.setattr(test_server, "_serve_config", lambda *_args, **_kwargs: _CONFIG)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        root = tmp_path / "plain"
        root.mkdir()
        runtime.drivers = FakeDrivers()
        project = runtime.resolve_project(str(root))
        board = runtime.database.create_board(project.id, "wave", PHASES)
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        yield SimpleNamespace(client=client, runtime=runtime, root=root, project=project, board=board, app=app, texts=[])


async def _call(env, name: str, arguments: dict) -> tuple[bool, dict]:
    response = await env.client.call_tool(name, arguments)
    text = response.content[0].text
    env.texts.append(text)
    return response.is_error, json.loads(text)


async def _open(env, **overrides) -> dict:
    arguments = {
        "path": str(env.root), "session": "wave", "phase": 1, "agent": "worker", "model": "sonnet",
        "prompt": "Do phase 1.", **overrides,
    }
    is_error, payload = await _call(env, "open_host_job", arguments)
    assert not is_error, payload
    return payload["job"]


def _token(env, job_id: str) -> str:
    return (env.runtime.config.home / "host-tokens" / job_id).read_text(encoding="utf-8").strip()


async def _http(env, route: str, payload: dict, **kwargs):
    return await api_request(env.app, route, body=json.dumps(payload).encode("utf-8"), **kwargs)


async def _eventually(check, timeout_s: float = 5.0) -> None:
    deadline = time.monotonic() + timeout_s
    while not check():
        assert time.monotonic() < deadline, "condition not reached"
        await asyncio.sleep(0.01)


@pytest.mark.asyncio
async def test_open_creates_running_job_attempt_plan_entry_and_private_token_file(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        assert (job["state"], job["agent"], job["session"], job["phase"]) == ("running", "worker", "wave", 1)
        record = env.runtime.database.job_record(job["id"])
        assert (record["owner"], record["board_id"], record["phase"], record["pgid"], record["state"]) == (
            "host", env.board.id, 1, None, "running",
        )
        assert record["prompt"] == "Do phase 1."
        attempts = env.runtime.database.job_attempts(job["id"])
        assert [(a["seq"], a["reason"], a["target"], a["backend"], a["model"], a["state"]) for a in attempts] == [
            (1, "initial", "host", "claude", "sonnet", "running"),
        ]
        plan = json.loads(record["plan_json"])
        assert [(t["id"], t["backend"], t["model"]) for t in plan["targets"]] == [("host", "claude", "sonnet")]
        token_file = env.runtime.config.home / "host-tokens" / job["id"]
        token = token_file.read_text(encoding="utf-8").strip()
        assert token
        assert env.runtime.ask_registry.validate_token(token, job["id"]) == job["id"]
        assert token not in "".join(env.texts)
        if os.name == "posix":
            assert stat.S_IMODE(token_file.stat().st_mode) == 0o600
            assert stat.S_IMODE(token_file.parent.stat().st_mode) == 0o700


@pytest.mark.asyncio
async def test_open_rejects_unknown_board_and_phase_without_writing_a_job(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        for overrides in ({"session": "nope"}, {"phase": 9}, {"model": " "}, {"prompt": " "}):
            is_error, payload = await _call(env, "open_host_job", {
                "path": str(env.root), "session": "wave", "phase": 1, "agent": "worker", "model": "sonnet",
                "prompt": "p", **overrides,
            })
            assert is_error and payload["code"] == "invalid_request", overrides
        assert env.runtime.database.jobs(env.project.id) == []
        tokens = env.runtime.config.home / "host-tokens"
        assert not tokens.exists() or not list(tokens.iterdir())


@pytest.mark.asyncio
async def test_close_succeeded_stores_result_revokes_token_and_removes_file(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        is_error, closed = await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "ERP reply"})
        assert not is_error and closed["job"]["state"] == "succeeded"
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert (waited["job"]["state"], waited["result"]) == ("succeeded", "ERP reply")
        assert [a["state"] for a in env.runtime.database.job_attempts(job["id"])] == ["succeeded"]
        with pytest.raises(AskAuthError):
            env.runtime.ask_registry.validate_token(token)
        assert not (env.runtime.config.home / "host-tokens" / job["id"]).exists()
        is_error, again = await _call(env, "close_host_job", {"job_id": job["id"], "state": "failed", "error": "late"})
        assert is_error and again["code"] == "invalid_state"
        assert env.runtime.database.job(job["id"]).state == "succeeded"
        assert token not in "".join(env.texts)


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["failed", "cancelled"])
async def test_close_failed_and_cancelled_store_the_error(tmp_path, monkeypatch, state):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        is_error, _closed = await _call(env, "close_host_job", {"job_id": job["id"], "state": state, "error": "stopped"})
        assert not is_error
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert waited["job"]["state"] == state
        assert env.runtime.database.job_record(job["id"])["error"] == "stopped"
        assert [a["state"] for a in env.runtime.database.job_attempts(job["id"])] == [state]


@pytest.mark.asyncio
async def test_close_rejects_unknown_and_external_jobs(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        is_error, payload = await _call(env, "close_host_job", {"job_id": "missing", "state": "failed"})
        assert is_error and payload["code"] == "unknown_job"
        _is_error, submitted = await _call(env, "submit", {"path": str(env.root), "agent": "advise", "prompt": "x"})
        external = submitted["job"]["id"]
        await env.runtime.wait(external, 5)
        is_error, payload = await _call(env, "close_host_job", {"job_id": external, "state": "failed"})
        assert is_error and payload["code"] == "invalid_request"


@pytest.mark.asyncio
async def test_host_token_works_on_board_steps_and_ask_routes(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        env.runtime.database.add_post(
            env.board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body="Do it", mentions=[],
        )
        status, body, _ = await _http(env, "/board/prompt", {"token": token})
        assert (status, body["post"]["body"]) == (200, "Do it")
        status, _body, _ = await _http(env, "/board/post", {"token": token, "kind": "note", "body": "hello"})
        assert status == 200
        notes = env.runtime.database.posts(env.board.id, kind="note")
        assert [(post.author_kind, post.author_job_id, post.phase) for post in notes] == [("job", job["id"], 1)]
        steps = [{"title": "Edit", "status": "in_progress"}]
        status, _body, _ = await _http(env, "/steps", {"token": token, "steps": steps})
        assert status == 200
        assert env.runtime.database.job_steps(job["id"]) == steps
        asking = asyncio.create_task(_http(env, "/ask", {"token": token, "question": "Which file?"}))
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 5})
        assert waited["pending_question"]["text"] == "Which file?"
        await env.runtime.job_answer(job["id"], "one.py")
        status, body, _ = await asking
        assert (status, body) == (200, {"answer": "one.py"})
        assert token not in "".join(env.texts)


def test_token_files_reject_job_ids_with_path_separators(tmp_path):
    from refract.host_tokens import token_path

    assert token_path(tmp_path, "job-1") == tmp_path / "host-tokens" / "job-1"
    for bad in ("../x", "a/b", "a\\b", "..", ".", "", "a\x00b"):
        with pytest.raises(ValueError):
            token_path(tmp_path, bad)


def test_token_files_write_read_remove_and_purge(tmp_path):
    from refract.host_tokens import purge_tokens, read_token, remove_token, token_path, write_token

    path = write_token(tmp_path, "job-1", "secret-1")
    write_token(tmp_path, "job-2", "secret-2")
    assert (path, read_token(tmp_path, "job-1")) == (token_path(tmp_path, "job-1"), "secret-1")
    if os.name == "posix":
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
        assert stat.S_IMODE(path.parent.stat().st_mode) == 0o700
    remove_token(tmp_path, "job-1")
    remove_token(tmp_path, "job-1")
    assert not path.exists()
    assert purge_tokens(tmp_path) == 1
    assert list((tmp_path / "host-tokens").iterdir()) == []
    assert purge_tokens(tmp_path / "missing") == 0


@pytest.mark.asyncio
@pytest.mark.parametrize("call", ["validate", "steps", "ask"])
async def test_each_worker_call_moves_the_lease_deadline(tmp_path, monkeypatch, call):
    clock = Clock()
    async with _env(tmp_path, monkeypatch) as env:
        registry = env.runtime.ask_registry
        registry._clock = clock
        job = await _open(env)
        token = _token(env, job["id"])
        clock.now += 3000
        asking = None
        if call == "validate":
            registry.validate_token(token)
        elif call == "steps":
            status, _body, _ = await _http(env, "/steps", {"token": token, "steps": [{"title": "Edit", "status": "done"}]})
            assert status == 200
        else:
            asking = asyncio.create_task(_http(env, "/ask", {"token": token, "question": "q?"}))
            await _eventually(lambda: env.runtime.database.open_question(job["id"]) is not None)
        clock.now += 3000
        assert registry.expired_jobs() == []
        clock.now += 700
        assert registry.expired_jobs() == [job["id"]]
        if asking is not None:
            asking.cancel()
            await asyncio.gather(asking, return_exceptions=True)


@pytest.mark.asyncio
async def test_lease_expiry_interrupts_job_and_attempt_revokes_token_and_expires_the_question(tmp_path, monkeypatch):
    clock = Clock()
    async with _env(tmp_path, monkeypatch) as env:
        registry = env.runtime.ask_registry
        registry._clock = clock
        job = await _open(env)
        token = _token(env, job["id"])
        asking = asyncio.create_task(registry.ask(token, "q?", 300))
        await _eventually(lambda: env.runtime.database.open_question(job["id"]) is not None)
        question_id = env.runtime.database.open_question(job["id"])["id"]
        assert registry.expired_jobs() == []
        clock.now += 3601
        with pytest.raises(AskAuthError):
            registry.validate_token(token)
        assert registry.expired_jobs() == [job["id"]]
        assert await env.runtime.expire_host_leases() == [job["id"]]
        assert await asyncio.wait_for(asking, 5) == NO_ANSWER_TEXT
        assert env.runtime.database.job(job["id"]).state == "interrupted"
        assert [a["state"] for a in env.runtime.database.job_attempts(job["id"])] == ["interrupted"]
        assert env.runtime.database.question(question_id)["state"] == "expired"
        assert registry.expired_jobs() == []
        with pytest.raises(AskAuthError):
            registry.validate_token(token)
        assert not (env.runtime.config.home / "host-tokens" / job["id"]).exists()
        is_error, payload = await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "late"})
        assert is_error and payload["code"] == "invalid_state"
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert waited["job"]["state"] == "interrupted"
        assert token not in "".join(env.texts)


@pytest.mark.asyncio
async def test_runtime_task_expires_host_jobs_past_their_lease(tmp_path, monkeypatch):
    monkeypatch.setattr(runtime_module, "HOST_LEASE_SWEEP_INTERVAL_S", 0.01)
    clock = Clock()
    async with _env(tmp_path, monkeypatch) as env:
        env.runtime.ask_registry._clock = clock
        job = await _open(env)
        clock.now += 3601
        token_file = env.runtime.config.home / "host-tokens" / job["id"]
        await _eventually(lambda: env.runtime.database.job(job["id"]).state == "interrupted" and not token_file.exists())


@pytest.mark.asyncio
async def test_daemon_start_interrupts_host_jobs_without_a_kill_and_purges_token_files(tmp_path, monkeypatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("REFRACT_HOME", str(home))
    config_path = home / "config.toml"
    config_path.write_text(_CONFIG, encoding="utf-8")
    root = tmp_path / "plain"
    root.mkdir()
    first = Runtime(load_config(config_path))
    first.drivers = FakeDrivers()
    await first.start()
    project = first.resolve_project(str(root))
    first.database.create_board(project.id, "wave", PHASES)
    job = await first.open_host_job(str(root), "wave", 1, "worker", "sonnet", "go")
    token_file = first.config.home / "host-tokens" / job.id
    assert token_file.exists()
    await first.close()
    killed: list[tuple] = []
    monkeypatch.setattr("refract.runner.recovery.kill_stale_group", lambda *args: killed.append(args))
    second = Runtime(load_config(config_path))
    second.drivers = FakeDrivers()
    await second.start()
    try:
        assert second.database.job(job.id).state == "interrupted"
        assert [a["state"] for a in second.database.job_attempts(job.id)] == ["interrupted"]
        assert killed == []
        assert list(token_file.parent.iterdir()) == []
    finally:
        await second.close()


@pytest.mark.asyncio
async def test_cancel_rejects_a_host_job_in_the_tool_and_the_dashboard_and_keeps_its_token(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        is_error, payload = await _call(env, "cancel", {"job_id": job["id"]})
        assert is_error and payload["code"] == "invalid_state"
        assert payload["next_action"] == CANCEL_ACTION
        status, body, _ = await api_request(env.app, f"/dashboard/api/jobs/{job['id']}/cancel", headers=valid_headers())
        assert status == 409 and body["code"] == "invalid_state"
        assert CANCEL_ACTION in json.dumps(body)
        assert env.runtime.database.job(job["id"]).state == "running"
        assert env.runtime.ask_registry.validate_token(token) == job["id"]
        await _call(env, "close_host_job", {"job_id": job["id"], "state": "cancelled"})
        is_error, payload = await _call(env, "cancel", {"job_id": job["id"]})
        assert not is_error and payload["cancel_status"] == "already_terminal"


@pytest.mark.asyncio
async def test_submit_from_job_rejects_a_host_job_in_any_state(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        for state in ("running", "succeeded"):
            if state == "succeeded":
                await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "done"})
            is_error, payload = await _call(env, "submit", {"path": str(env.root), "from_job": job["id"]})
            assert is_error and payload["code"] == "invalid_request", state
        assert [item.id for item in env.runtime.database.jobs(env.project.id)] == [job["id"]]


@pytest.mark.asyncio
async def test_host_job_uses_no_scheduler_capacity_and_blocks_no_external_job(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        assert env.runtime.scheduler.active_jobs == 0
        _is_error, submitted = await _call(env, "submit", {"path": str(env.root), "agent": "worker", "prompt": "x", "session": "wave"})
        done = await env.runtime.wait(submitted["job"]["id"], 5)
        assert done.state == "succeeded"
        assert env.runtime.database.job(job["id"]).state == "running"
        assert env.runtime.shutdown_if_idle() == {"stopping": False, "running": 1, "queued": 0}


@pytest.mark.asyncio
async def test_review_of_a_host_job_excludes_the_claude_target_with_the_same_model(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env, model="sonnet")
        await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "done"})
        is_error, submitted = await _call(env, "submit", {
            "path": str(env.root), "agent": "review", "prompt": "review it", "review_of": [job["id"]],
        })
        assert not is_error, submitted
        record = env.runtime.database.job_record(submitted["job"]["id"])
        plan = json.loads(record["plan_json"])
        assert ([t["id"] for t in plan["targets"]], plan["excluded_targets"]) == (["b"], ["a"])
        done = await env.runtime.wait(submitted["job"]["id"], 5)
        assert (done.state, done.target_id) == ("succeeded", "b")


def _posts(env, kind: str):
    return env.runtime.database.posts(env.board.id, kind=kind)


async def _ask(env, job: dict, question: str = "Which file?"):
    asking = asyncio.create_task(_http(env, "/ask", {"token": _token(env, job["id"]), "question": question}))
    await _eventually(lambda: env.runtime.database.open_question(job["id"]) is not None)
    return asking, env.runtime.database.open_question(job["id"])["id"]


@pytest.mark.asyncio
async def test_host_question_and_mcp_answer_write_one_post_each_and_stale_question_id_is_rejected(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        with env.runtime.hub.subscribe() as subscription:
            asking, question_id = await _ask(env, job)
            [question] = _posts(env, "question")
            assert (question.author_kind, question.author_job_id, question.phase, question.body, question.mentions) == (
                "job", job["id"], 1, "Which file?", (),
            )
            await asyncio.sleep(0.05)
            assert ("", "board") in subscription.drain()
            assert _posts(env, "answer") == []
            is_error, stale = await _call(env, "answer", {
                "job_id": job["id"], "answer": "wrong", "question_id": str(question_id + 1),
            })
            assert is_error and stale["code"] == "invalid_state"
            assert _posts(env, "answer") == []
            assert env.runtime.database.open_question(job["id"]) is not None
            is_error, _answered = await _call(env, "answer", {
                "job_id": job["id"], "answer": "one.py", "question_id": str(question_id),
            })
            assert not is_error
            status, body, _ = await asking
            assert (status, body) == (200, {"answer": "one.py"})
            await asyncio.sleep(0.05)
            assert ("", "board") in subscription.drain()
        [answer] = _posts(env, "answer")
        assert (answer.author_kind, answer.author_job_id, answer.phase, answer.body, answer.mentions) == (
            "coordinator", None, 1, "one.py", (f"job:{job['id']}",),
        )
        assert len(_posts(env, "question")) == 1


@pytest.mark.asyncio
async def test_mcp_answer_without_question_id_answers_the_open_question(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        asking, _question_id = await _ask(env, job)
        is_error, _answered = await _call(env, "answer", {"job_id": job["id"], "answer": "one.py"})
        assert not is_error
        assert (await asking)[1] == {"answer": "one.py"}
        assert [post.author_kind for post in _posts(env, "answer")] == ["coordinator"]


@pytest.mark.asyncio
async def test_dashboard_answer_writes_an_answer_post_by_the_user(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        asking, question_id = await _ask(env, job)
        status, _body, _ = await _http(
            env, f"/dashboard/api/jobs/{job['id']}/answer", {"answer": "two.py", "question_id": str(question_id)},
            headers=valid_headers(),
        )
        assert status == 200
        assert (await asking)[1] == {"answer": "two.py"}
        [answer] = _posts(env, "answer")
        assert (answer.author_kind, answer.author_job_id, answer.body, answer.mentions) == (
            "user", None, "two.py", (f"job:{job['id']}",),
        )


@pytest.mark.asyncio
async def test_expired_question_keeps_its_question_post_and_gets_no_answer_post(tmp_path, monkeypatch):
    clock = Clock()
    async with _env(tmp_path, monkeypatch) as env:
        env.runtime.ask_registry._clock = clock
        job = await _open(env)
        asking, question_id = await _ask(env, job)
        clock.now += 3601
        assert await env.runtime.expire_host_leases() == [job["id"]]
        assert (await asking)[1] == {"answer": NO_ANSWER_TEXT}
        assert env.runtime.database.question(question_id)["state"] == "expired"
        assert len(_posts(env, "question")) == 1
        assert _posts(env, "answer") == []
        assert _posts(env, "result") == []


@pytest.mark.asyncio
async def test_host_job_closed_succeeded_gets_one_result_post_and_a_board_event(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        with env.runtime.hub.subscribe() as subscription:
            is_error, _closed = await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "ERP reply"})
            assert not is_error
            await asyncio.sleep(0.05)
            assert ("", "board") in subscription.drain()
        [post] = _posts(env, "result")
        assert (post.author_kind, post.author_job_id, post.phase, post.body, post.mentions) == (
            "job", job["id"], 1, "ERP reply", (),
        )
        is_error, again = await _call(env, "close_host_job", {"job_id": job["id"], "state": "succeeded", "result": "again"})
        assert is_error and again["code"] == "invalid_state"
        assert len(_posts(env, "result")) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["failed", "cancelled"])
async def test_host_job_closed_without_success_gets_no_result_post_and_no_board_event(tmp_path, monkeypatch, state):
    async with _env(tmp_path, monkeypatch) as env:
        job = await _open(env)
        with env.runtime.hub.subscribe() as subscription:
            await _call(env, "close_host_job", {"job_id": job["id"], "state": state, "error": "stopped"})
            await asyncio.sleep(0.05)
            assert ("", "board") not in subscription.drain()
        assert _posts(env, "result") == []


@pytest.mark.asyncio
async def test_succeeded_external_board_job_gets_one_result_post_and_a_board_event(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        env.runtime.database.add_post(
            env.board.id, phase=1, author_kind="coordinator", author_job_id=None, kind="prompt", body="Do it", mentions=[],
        )
        with env.runtime.hub.subscribe() as subscription:
            is_error, submitted = await _call(env, "submit", {
                "path": str(env.root), "agent": "worker", "prompt": "x", "session": "wave", "phase": 1,
            })
            assert not is_error, submitted
            job_id = submitted["job"]["id"]
            done = await env.runtime.wait(job_id, 5)
            assert done.state == "succeeded"
            await asyncio.sleep(0.05)
            assert ("", "board") in subscription.drain()
        [post] = _posts(env, "result")
        assert (post.author_kind, post.author_job_id, post.phase, post.body) == ("job", job_id, 1, done.result.text)


@pytest.mark.asyncio
async def test_succeeded_job_without_a_board_phase_adds_no_post(tmp_path, monkeypatch):
    async with _env(tmp_path, monkeypatch) as env:
        _is_error, submitted = await _call(env, "submit", {"path": str(env.root), "agent": "advise", "prompt": "x"})
        done = await env.runtime.wait(submitted["job"]["id"], 5)
        assert done.state == "succeeded"
        assert env.runtime.database.posts(env.board.id) == []
