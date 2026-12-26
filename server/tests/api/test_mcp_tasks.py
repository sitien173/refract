"""The `wait` task extension of the MCP API, against a daemon that runs as a subprocess."""

from __future__ import annotations

import json
import threading
import time

import pytest

from tests.api.support import (
    bb_close_host_job,
    bb_open_host_job,
    bb_project,
    bb_seed_board,
    wait_until,
)
from tests.contract import conftest as contract_conftest
from tests.contract.conftest import wait_for_file

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

TASKS = "io.modelcontextprotocol/tasks"


def _bb_post(daemon, method, params=None, *, enabled=True):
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


async def _running_host_job(daemon, tmp_path):
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        return await bb_open_host_job(daemon, session, root)


@pytest.mark.asyncio
async def test_blackbox_a_pending_question_completes_a_task(daemon, tmp_path):
    job_id, token = await _running_host_job(daemon, tmp_path)
    task = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 30})
    assert task["resultType"] == "task"
    asking = threading.Thread(target=lambda: daemon.http_request(
        "POST", "/ask", body={"token": token, "question": "question"}, timeout=30,
    ))
    asking.start()

    def settled():
        found = _bb_post(daemon, "tasks/get", {"taskId": task["taskId"]})["result"]
        return found if found["status"] != "working" else None

    try:
        completed = wait_until(settled)
    finally:
        # A cancel ends the open question, so the request of the asking thread returns.
        _bb_tool(daemon, "cancel", {"job_id": job_id}, enabled=False)
        asking.join(30)
    assert completed["status"] == "completed"
    assert completed["result"]["structuredContent"]["pending_question"]


@pytest.mark.asyncio
async def test_blackbox_a_large_task_result_fits_the_wire_limit(daemon, tmp_path):
    job_id, _token = await _running_host_job(daemon, tmp_path)
    task = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 30})
    bb_close_host_job(daemon, job_id, "succeeded", "large output " * 5000)
    completed = _bb_post(daemon, "tasks/get", {"taskId": task["taskId"]})
    normal = _bb_tool(daemon, "wait", {"job_ids": [job_id], "timeout_s": 0}, enabled=False)
    assert completed["result"]["result"]["content"] == normal["content"]
    assert len(json.dumps(completed, ensure_ascii=False).encode("utf-8")) < 9000
