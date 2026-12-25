from __future__ import annotations

import asyncio
import json
import time
from types import SimpleNamespace

import pytest

from refract.api.mcp import tasks, tools
from tests.contract import conftest as contract_conftest
from tests.test_server import (
    _v2026_messages,
    v2026_http,  # noqa: F401
)

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

TASKS = "io.modelcontextprotocol/tasks"


def _post(client, method, params=None, *, enabled=True):
    meta = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {"extensions": {TASKS: {}}} if enabled else {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
    }
    headers = {
        "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2026-07-28",
        "Mcp-Method": method,
    }
    if method == "tools/call":
        headers["Mcp-Name"] = params["name"]
    response = client.post("/mcp", headers=headers, json={
        "jsonrpc": "2.0", "id": 1, "method": method, "params": {**(params or {}), "_meta": meta},
    })
    assert response.status_code in (200, 400), response.text
    return _v2026_messages(response)[-1]


@pytest.fixture
def jobs(request, monkeypatch):
    client, runtime = request.getfixturevalue("v2026_http")
    job = SimpleNamespace(id="job-1", state="running")
    question = [False]
    monkeypatch.setattr(runtime.database, "job", lambda job_id: job if job_id == job.id else None)
    monkeypatch.setattr(runtime.database, "wait_snapshot", lambda ids: [
        (job if job_id == job.id else None, question[0]) for job_id in ids
    ])
    async def response(_runtime, current, **kwargs):
        return json.dumps({
            "job": {"state": current.state}, "result": "", "truncated": False, "result_path": None,
            "pending_question": {"text": "question"} if question[0] else None, "failure_kind": None,
            "error": None, "next_target": None, "model": None, "duration_ms": None,
            "tokens": {}, "steps": None, "attempts": [],
        })
    monkeypatch.setattr(tools, "_job_response", response)
    monkeypatch.setattr(tasks, "_job_response", response)
    return client, job, question


def _wait(client, *, enabled=True, timeout=5):
    return _post(client, "tools/call", {"name": "wait", "arguments": {
        "job_ids": ["job-1"], "timeout_s": timeout,
    }}, enabled=enabled)


@pytest.mark.python_only
def test_wait_task_completes_with_normal_result(jobs):
    client, job, _ = jobs
    started = time.monotonic()
    task = _wait(client)["result"]
    assert time.monotonic() - started < 1
    assert task["resultType"] == "task"
    assert task["taskId"].startswith("wait-")
    assert task["status"] == "working"
    assert task["ttlMs"] == 7200000
    assert task["pollIntervalMs"] == 10000
    pending = _post(client, "tasks/get", {"taskId": task["taskId"]})["result"]
    assert pending["status"] == "working"
    assert "running" in pending["statusMessage"]
    job.state = "succeeded"
    completed = _post(client, "tasks/get", {"taskId": task["taskId"]})["result"]
    normal = _wait(client, enabled=False, timeout=0)["result"]
    assert completed["status"] == "completed"
    assert completed["result"]["content"] == normal["content"]
    assert completed["result"]["structuredContent"] == normal["structuredContent"]
    assert len(json.dumps(completed, ensure_ascii=False).encode("utf-8")) < 9000


@pytest.mark.python_only
def test_question_and_cancel_tasks(jobs):
    client, job, question = jobs
    task = _wait(client)["result"]
    assert task["resultType"] == "task"
    question[0] = True
    assert _post(client, "tasks/get", {"taskId": task["taskId"]})["result"]["status"] == "completed"
    question[0] = False
    task = _wait(client)["result"]
    assert _post(client, "tasks/cancel", {"taskId": task["taskId"]})["result"]["status"] == "cancelled"
    assert job.state == "running"
    assert _post(client, "tasks/update", {"taskId": task["taskId"], "inputResponses": {}})["result"]
    assert _post(client, "tasks/get", {"taskId": "missing"})["error"]["code"] == -32602


@pytest.mark.python_only
def test_immediate_wait_with_extension_returns_running_job(jobs):
    client, _, _ = jobs
    result = _wait(client, timeout=0)["result"]
    assert result.get("resultType") != "task"
    assert result["structuredContent"]["job"]["state"] == "running"
    assert result["content"]


@pytest.mark.python_only
def test_immediate_wait_and_unadvertised_wait_are_normal(jobs):
    client, job, question = jobs
    assert "content" in _wait(client, enabled=False, timeout=0)["result"]
    question[0] = True
    assert "content" in _wait(client)["result"]
    question[0] = False
    job.state = "succeeded"
    assert "content" in _wait(client)["result"]
    assert "content" in _wait(client, enabled=False)["result"]


@pytest.mark.asyncio
@pytest.mark.parametrize("stage", ["snapshot", "render"])
@pytest.mark.python_only
async def test_cancel_wins_over_in_flight_get(stage, monkeypatch):
    extension = tasks.WaitTasks()
    task = tasks._Task(["job"], "created", "updated", time.monotonic() + 100)
    extension._tasks["task"] = task
    params = tasks._TaskParams(taskId="task")
    started, resume = asyncio.Event(), asyncio.Event()
    job = SimpleNamespace(id="job", state="succeeded")
    runtime = SimpleNamespace(database=SimpleNamespace(wait_snapshot=object()))
    ctx = SimpleNamespace(lifespan_context=runtime)

    async def snapshot(*args):
        if stage == "snapshot":
            started.set()
            await resume.wait()
            return [(None, False)]
        return [(job, False)]

    async def render(*args, **kwargs):
        started.set()
        await resume.wait()
        return "{}"

    monkeypatch.setattr(tasks, "run_db", snapshot)
    monkeypatch.setattr(tasks, "_job_response", render)
    pending = asyncio.create_task(extension.get(ctx, params))
    await started.wait()
    await extension.cancel(ctx, params)
    resume.set()
    result = await pending
    assert result["status"] == "cancelled"
    assert task.status == "cancelled"
    assert "result" not in result and "error" not in result


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_render_failure_fails_task(monkeypatch):
    extension = tasks.WaitTasks()
    extension._tasks["task"] = tasks._Task(["job"], "created", "updated", time.monotonic() + 100)
    params = tasks._TaskParams(taskId="task")
    ctx = SimpleNamespace(lifespan_context=SimpleNamespace(database=SimpleNamespace(wait_snapshot=object())))

    async def snapshot(*args):
        return [(SimpleNamespace(id="job", state="succeeded"), False)]

    async def render(*args, **kwargs):
        raise ValueError("private failure")

    monkeypatch.setattr(tasks, "run_db", snapshot)
    monkeypatch.setattr(tasks, "_job_response", render)
    result = await extension.get(ctx, params)
    assert result["status"] == "failed"
    assert result["error"]["code"] == -32603
    assert "private failure" not in result["error"]["message"]


@pytest.mark.python_only
def test_empty_job_id_matches_normal_wait(jobs):
    client, _, _ = jobs
    args = {"name": "wait", "arguments": {"job_ids": [""], "timeout_s": 0}}
    enabled = _post(client, "tools/call", args)["result"]
    normal = _post(client, "tools/call", args, enabled=False)["result"]
    assert enabled["isError"] and normal["isError"]
    assert json.loads(enabled["content"][0]["text"])["code"] == "unknown_job"
    assert enabled["content"] == normal["content"]


@pytest.mark.python_only
def test_discover_advertises_tasks(jobs):
    client, _, _ = jobs
    result = _post(client, "server/discover")["result"]
    assert TASKS in result["capabilities"]["extensions"]


@pytest.mark.python_only
def test_abandoned_and_finished_tasks_expire():
    extension = tasks.WaitTasks()
    now = time.monotonic()
    extension._tasks = {
        "working": tasks._Task(["job"], "created", "updated", now - 1),
        "finished": tasks._Task(["job"], "created", "updated", now - 1, status="completed"),
        "retained": tasks._Task(["job"], "created", "updated", now + 3600, status="completed"),
    }
    extension._prune()
    assert set(extension._tasks) == {"retained"}


@pytest.mark.python_only
def test_large_task_result_fits_wire_limit(jobs, tmp_path, monkeypatch):
    from refract.api.mcp.responses import render_result

    client, job, _ = jobs
    full = "large output " * 5000
    async def response(_runtime, current, **kwargs):
        payload = {
            "job": {"state": current.state}, "result": full, "truncated": False, "result_path": None,
            "pending_question": None, "failure_kind": None, "error": None, "next_target": None,
            "model": None, "duration_ms": None, "tokens": {}, "steps": None, "attempts": [],
        }
        return render_result(payload, full, tmp_path, current.id, structured=True)

    monkeypatch.setattr(tasks, "_job_response", response)
    monkeypatch.setattr(tools, "_job_response", response)
    task = _wait(client)["result"]
    job.state = "succeeded"
    result = _post(client, "tasks/get", {"taskId": task["taskId"]})
    normal = _wait(client, enabled=False, timeout=0)["result"]
    assert result["result"]["result"]["content"] == normal["content"]
    assert len(json.dumps(result, ensure_ascii=False).encode("utf-8")) < 9000


# ---- black-box tests: the daemon of tests/contract/conftest.py runs as a subprocess (Python or REFRACT_BIN) ----------

def _bb_post(daemon, method, params=None, *, enabled=True):
    from tests.contract.conftest import HttpResponse  # noqa: F401

    meta = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {"extensions": {TASKS: {}}} if enabled else {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
    }
    headers = {
        "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2026-07-28",
        "Mcp-Method": method,
    }
    if method == "tools/call":
        headers["Mcp-Name"] = params["name"]
    response = daemon.http_request("POST", "/mcp", headers=headers, body={
        "jsonrpc": "2.0", "id": 1, "method": method, "params": {**(params or {}), "_meta": meta},
    })
    assert response.status in (200, 400), response.body
    text = response.body.decode("utf-8")
    if response.headers["content-type"].startswith("text/event-stream"):
        messages = [
            json.loads(line.removeprefix("data:").strip())
            for line in text.splitlines()
            if line.startswith("data:") and line.removeprefix("data:").strip()
        ]
        return messages[-1]
    return json.loads(text)


def _bb_tool(daemon, name, arguments, *, enabled=True):
    return _bb_post(daemon, "tools/call", {"name": name, "arguments": arguments}, enabled=enabled)["result"]


def _bb_submit_blocking(daemon, ready_name):
    submitted = _bb_tool(daemon, "submit", {
        "path": str(daemon.repo), "agent": "advise", "prompt": f"E2E_MODE=block E2E_READY_NAME={ready_name}",
    }, enabled=False)
    from tests.contract.conftest import wait_for_file

    wait_for_file(daemon.ready_file(ready_name))
    return json.loads(submitted["content"][0]["text"])["job"]["id"]


def test_blackbox_a_running_wait_returns_a_task_that_completes_with_the_normal_result(daemon):
    job_id = _bb_submit_blocking(daemon, "task_run.ready")
    started = time.monotonic()
    task = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 5})
    assert time.monotonic() - started < 3
    assert task["resultType"] == "task"
    assert task["taskId"].startswith("wait-")
    assert task["status"] == "working"
    assert task["ttlMs"] == 7200000
    assert task["pollIntervalMs"] == 10000
    pending = _bb_post(daemon, "tasks/get", {"taskId": task["taskId"]})["result"]
    assert pending["status"] == "working"
    assert "running" in pending["statusMessage"]
    _bb_tool(daemon, "cancel", {"job_id": job_id}, enabled=False)
    deadline = time.monotonic() + 15
    completed = pending
    while completed["status"] == "working" and time.monotonic() < deadline:
        time.sleep(0.1)
        completed = _bb_post(daemon, "tasks/get", {"taskId": task["taskId"]})["result"]
    normal = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 0}, enabled=False)
    assert completed["status"] == "completed"
    assert completed["result"]["content"] == normal["content"]
    assert completed["result"]["structuredContent"] == normal["structuredContent"]
    assert len(json.dumps(completed, ensure_ascii=False).encode("utf-8")) < 9000


def test_blackbox_cancel_update_and_unknown_task_ids(daemon):
    job_id = _bb_submit_blocking(daemon, "task_cancel.ready")
    task = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 5})
    assert task["resultType"] == "task"
    cancelled = _bb_post(daemon, "tasks/cancel", {"taskId": task["taskId"]})["result"]
    assert cancelled["status"] == "cancelled"
    assert cancelled["taskId"] == task["taskId"]
    after = _bb_post(daemon, "tasks/get", {"taskId": task["taskId"]})["result"]
    assert after["status"] == "cancelled"
    assert "result" not in after and "error" not in after
    assert _bb_post(daemon, "tasks/update", {"taskId": task["taskId"], "inputResponses": {}})["result"] is not None
    assert _bb_post(daemon, "tasks/get", {"taskId": "missing"})["error"]["code"] == -32602
    running = json.loads(_bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 0}, enabled=False)["content"][0]["text"])
    assert running["job"]["state"] == "running"
    _bb_tool(daemon, "cancel", {"job_id": job_id}, enabled=False)


def test_blackbox_a_wait_that_cannot_be_a_task_is_a_normal_result(daemon):
    job_id = _bb_submit_blocking(daemon, "task_normal.ready")
    immediate = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 0})
    assert immediate.get("resultType") != "task"
    assert immediate["structuredContent"]["job"]["state"] == "running"
    assert immediate["content"]
    undeclared = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 1}, enabled=False)
    assert undeclared.get("resultType") != "task"
    assert "content" in undeclared
    empty = _bb_tool(daemon, "wait", {"job_ids": [""], "timeout_s": 0})
    normal = _bb_tool(daemon, "wait", {"job_ids": [""], "timeout_s": 0}, enabled=False)
    assert empty["isError"] and normal["isError"]
    assert json.loads(empty["content"][0]["text"])["code"] == "unknown_job"
    assert empty["content"] == normal["content"]
    _bb_tool(daemon, "cancel", {"job_id": job_id}, enabled=False)


def test_blackbox_discover_advertises_tasks(daemon):
    result = _bb_post(daemon, "server/discover")["result"]
    assert TASKS in result["capabilities"]["extensions"]
