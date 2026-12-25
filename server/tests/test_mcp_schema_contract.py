"""Black-box tests of the MCP surface: tool list, input schemas, wait and submit payload shapes, and errors."""

from __future__ import annotations

import asyncio
import http.client
import json
import sqlite3
from contextlib import asynccontextmanager
from pathlib import Path

import pytest

from tests.contract import conftest as contract_conftest
from tests.contract.conftest import ContractDaemon
from tests.harness import MAX_RESPONSE_BYTES

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

# The frozen tool list and server instructions that the server must serve.
FIXTURE = json.loads((Path(__file__).parent / "fixtures" / "mcp_tool_list.json").read_text(encoding="utf-8"))
ENVELOPE_MARGIN_BYTES = 512
ERROR_CUT_MARKER = "... [error text cut]"

TOOL_SCHEMAS = {
    "submit": (
        {"path", "agent", "prompt", "profile", "session", "fresh", "from_job", "target", "review_of", "reasoning", "phase"},
        {"path"},
    ),
    "wait": ({"job_ids", "timeout_s"}, {"job_ids"}),
    "answer": ({"job_id", "answer", "question_id"}, {"job_id", "answer"}),
    "cancel": ({"job_id"}, {"job_id"}),
    "list": ({"path"}, {"path"}),
    "publish_progress": ({"path", "title", "steps"}, {"path", "title", "steps"}),
    "board_read": ({"path", "slug", "phase", "after", "limit", "post_ids", "view"}, {"path"}),
    "board_write": ({"path", "slug", "op", "data", "expected_revision"}, {"path", "slug", "op", "data"}),
    "board_post": ({"path", "slug", "kind", "body", "phase", "mentions"}, {"path", "slug", "kind", "body"}),
    "checkpoint": (
        {"path", "slug", "op", "phase", "label", "base", "target", "expected", "paths"},
        {"path", "slug", "op"},
    ),
}
JOB_KEYS = {
    "id", "project", "agent", "profile", "target_id", "session", "state", "from_job", "reasoning", "phase",
    "created_at", "updated_at",
}
WAIT_JOB_KEYS = JOB_KEYS
ATTEMPT_KEYS = {
    "seq", "reason", "target", "backend", "model", "reasoning", "state", "failure_kind",
    "started_at", "finished_at", "duration_ms", "replay_safe", "tokens",
}
WAIT_KEYS = {
    "job", "result", "truncated", "result_path", "pending_question", "failure_kind", "next_target", "model",
    "duration_ms", "tokens", "attempts", "steps", "error",
}
TOKEN_KEYS = {"context_used", "context_window", "input", "output", "cache_read", "cache_write"}
ERROR_KEYS = {"code", "message", "next_action", "retry_after_s"}
REMOVED_KEYS = {
    "project_id", "context_key", "fresh_session", "next_offset", "result_offset", "retryable",
    "source", "quality", "observed_at", "metadata", "next_target_token",
}
MODEL_REJECTED = "The 'gpt-x' model is not supported when using Codex with a ChatGPT account."


def _keys(value) -> set[str]:
    if isinstance(value, dict):
        return set(value).union(*(_keys(item) for item in value.values()))
    if isinstance(value, list):
        return set().union(*(_keys(item) for item in value))
    return set()


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    payload = json.loads(response.content[0].text)
    checked = {key: value for key, value in payload.items() if key != "agents"}  # v4 agents carry source
    assert not (_keys(checked) & REMOVED_KEYS), name
    if response.is_error:
        assert set(payload) <= ERROR_KEYS
        assert {"code", "message", "next_action"} <= set(payload)
        return {"error": payload}
    if name in {"list", "wait"}:
        assert response.structured_content == payload
    return payload


@asynccontextmanager
async def _client(daemon: ContractDaemon):
    async with daemon.mcp_session() as session:
        yield session


async def _submit(client, daemon: ContractDaemon, prompt: str, **extra) -> dict:
    arguments = {"path": str(daemon.repo), "agent": "advise", "prompt": prompt, **extra}
    return (await _call(client, "submit", arguments))["job"]


async def _wait(client, job_id: str, timeout_s: int = 30) -> dict:
    return await _call(client, "wait", {"job_ids": [job_id], "timeout_s": timeout_s})


def _execute(daemon: ContractDaemon, sql: str, params: tuple = ()) -> None:
    """Write to the daemon database, to store a state that no fake CLI can produce."""
    connection = sqlite3.connect(daemon.db_path, timeout=10)
    try:
        with connection:
            connection.execute(sql, params)
    finally:
        connection.close()


def _store_outcome(daemon: ContractDaemon, job_id: str, *, state: str = "failed", error: str = "") -> None:
    _execute(
        daemon,
        "UPDATE jobs SET state = ?, error = ?, failure_kind = 'target_fatal', result = '' WHERE id = ?",
        (state, error, job_id),
    )


def _store_attempts(daemon: ContractDaemon, job_id: str, count: int) -> None:
    """Replace the attempts of `job_id` with `count` closed attempts."""
    _execute(daemon, "DELETE FROM attempts WHERE job_id = ?", (job_id,))
    for seq in range(1, count + 1):
        _execute(
            daemon,
            "INSERT INTO attempts (job_id, seq, reason, target, model, state, failure_kind, replay_safe,"
            " started_at, finished_at) VALUES (?, ?, ?, 'claude-primary', 'm', 'failed', 'transient', 1, ?, ?)",
            (job_id, seq, "initial" if seq == 1 else "retry", "2026-01-01T00:00:00+00:00", "2026-01-01T00:00:01+00:00"),
        )


def _envelope_bytes(response) -> int:
    """The size of the wire envelope of one tool result, which the byte limit applies to."""
    envelope = {"content": [{"type": "text", "text": response.content[0].text}]}
    if response.structured_content is not None:
        envelope["structuredContent"] = response.structured_content
    envelope["isError"] = bool(response.is_error)
    return len(json.dumps(envelope, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))


async def _finished_job(client, daemon: ContractDaemon) -> str:
    job = await _submit(client, daemon, "finish")
    assert (await _wait(client, job["id"]))["job"]["state"] == "succeeded"
    return job["id"]


def _bb_rpc(daemon, method, params=None):
    meta = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
    }
    headers = {
        "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2026-07-28", "Mcp-Method": method,
    }
    if method == "tools/call":
        headers["Mcp-Name"] = params["name"]
    response = daemon.http_request("POST", "/mcp", headers=headers, body={
        "jsonrpc": "2.0", "id": 1, "method": method, "params": {**(params or {}), "_meta": meta},
    })
    assert response.status == 200, response.body
    assert response.headers["content-type"].startswith("application/json")
    return response.json()["result"]


def _served_tools(daemon) -> dict[str, dict]:
    return {tool["name"]: tool for tool in _bb_rpc(daemon, "tools/list")["tools"]}


def test_blackbox_mcp_surface_is_exactly_ten_tools_with_exact_input_schemas(daemon):
    tools = _served_tools(daemon)
    assert set(tools) == set(TOOL_SCHEMAS)
    assert len(tools) == 10
    for name, (properties, required) in TOOL_SCHEMAS.items():
        schema = tools[name]["inputSchema"]
        assert set(schema["properties"]) == properties, name
        assert set(schema.get("required", [])) == required, name
        arguments = {**{key: "x" for key in required}, "unknown": 1}
        rejected = _bb_rpc(daemon, "tools/call", {"name": name, "arguments": arguments})
        assert rejected["isError"], name
        assert json.loads(rejected["content"][0]["text"])["message"] == "Tool arguments are invalid.", name

    def field(tool: str, name: str) -> dict:
        return tools[tool]["inputSchema"]["properties"][name]

    assert field("submit", "fresh")["default"] is None
    assert field("submit", "review_of")["type"] == "array"
    assert field("submit", "review_of")["default"] == []
    assert field("submit", "reasoning")["type"] == "string"
    assert field("submit", "reasoning")["default"] == ""
    assert field("submit", "reasoning")["description"]
    assert field("submit", "phase")["default"] is None
    assert field("board_write", "op")["enum"] == [
        "create", "state", "phase", "claims", "release", "debt_add", "debt_remove",
    ]
    assert field("board_post", "kind")["enum"] == [
        "prompt", "note", "journal", "review", "message", "decision", "result", "question", "answer",
    ]
    assert field("board_read", "limit")["default"] == 50
    assert field("board_read", "post_ids")["type"] == "array"
    assert field("board_read", "post_ids")["default"] == []
    assert field("board_read", "view")["enum"] == ["", "journal"]
    assert field("board_read", "view")["default"] == ""
    assert field("checkpoint", "op")["enum"] == ["capture", "diff", "restore"]
    assert field("checkpoint", "paths")["default"] == []
    assert "reasoning" in tools["submit"]["description"]
    assert "target, fresh, and reasoning" in tools["submit"]["description"]
    assert field("wait", "job_ids")["type"] == "array"
    assert field("wait", "timeout_s")["default"] == 3600
    assert field("answer", "answer")["maxLength"] == 8192
    assert field("answer", "question_id")["default"] == ""
    assert field("publish_progress", "steps")["type"] == "array"
    assert len(FIXTURE["instructions"]) <= 2048
    assert "publish_progress" in FIXTURE["instructions"]


@pytest.mark.asyncio
async def test_list_submit_wait_from_subdirectory_returns_exact_v3_fields(daemon):
    subdirectory = daemon.repo / "pkg"
    subdirectory.mkdir()
    async with _client(daemon) as client:
        listed = await _call(client, "list", {"path": str(subdirectory)})
        assert set(listed) == {"active", "recent", "agents", "profiles"}
        assert listed["active"] == []
        assert listed["recent"] == []
        submitted = await _call(client, "submit", {"path": str(subdirectory), "agent": "advise", "prompt": "hello"})
        assert set(submitted) == {"job"}
        job = submitted["job"]
        assert set(job) == JOB_KEYS
        assert job["project"] == daemon.repo.resolve().as_posix()
        assert job["from_job"] in {"", None}
        assert job["phase"] is None
        waited = await _wait(client, job["id"])
        assert set(waited) == WAIT_KEYS
        assert set(waited["job"]) == WAIT_JOB_KEYS
        assert waited["job"]["state"] == "succeeded"
        assert waited["job"]["target_id"] == "claude-primary"
        assert set(waited["tokens"]) == TOKEN_KEYS
        assert waited["result"] == "E2E backend completed"
        assert waited["truncated"] is False
        assert waited["result_path"] is None
        assert waited["failure_kind"] is None
        assert waited["error"] is None
        assert waited["pending_question"] is None
        assert waited["steps"] is None
        assert waited["model"] == "fake-claude"
        assert waited["job"]["reasoning"] == ""
        assert len(waited["attempts"]) == 1
        assert set(waited["attempts"][0]) == ATTEMPT_KEYS
        assert waited["attempts"][0]["reasoning"] == ""
        relisted = await _call(client, "list", {"path": str(daemon.repo)})
        assert [item["id"] for item in relisted["recent"]] == [job["id"]]
        assert set(relisted["recent"][0]) == JOB_KEYS


@pytest.mark.asyncio
async def test_list_accepts_a_directory_outside_git_and_a_missing_path_is_invalid_path(daemon, tmp_path):
    plain = tmp_path / "plain"
    plain.mkdir()
    missing = plain / "missing"
    async with _client(daemon) as client:
        listed = await _call(client, "list", {"path": str(plain)})
        assert "error" not in listed
        assert listed["active"] == []
        submitted = await _call(client, "submit", {"path": str(missing), "agent": "advise", "prompt": "hello"})
        assert submitted["error"]["code"] == "invalid_path"
        missing_list = await _call(client, "list", {"path": str(missing)})
        assert missing_list["error"]["code"] == "invalid_path"


@pytest.mark.asyncio
async def test_long_result_is_truncated_with_full_text_at_result_path(daemon):
    full = "X" * 112640
    async with _client(daemon) as client:
        job = await _submit(client, daemon, "E2E_MODE=long")
        response = await client.call_tool("wait", {"job_ids": [job["id"]], "timeout_s": 30})
        waited = json.loads(response.content[0].text)
        assert response.structured_content == waited
        assert _envelope_bytes(response) < MAX_RESPONSE_BYTES
        assert waited["truncated"] is True
        assert 0 < len(waited["result"]) < len(full)
        assert full.startswith(waited["result"])
        assert Path(waited["result_path"]).read_text(encoding="utf-8") == full


@pytest.mark.asyncio
async def test_failed_job_reports_transient_kind_and_submit_from_job_returns_new_job(daemon):
    async with _client(daemon) as client:
        source = await _submit(client, daemon, "E2E_MODE=codex_fail_once_transient", profile="codex")
        failed = await _wait(client, source["id"])
        assert failed["job"]["state"] == "failed"
        assert failed["failure_kind"] == "transient"
        assert "rate_limit" in failed["error"]
        assert failed["next_target"] is None
        arguments = {"path": str(daemon.repo), "from_job": source["id"], "target": "codex-primary"}
        retried = await _call(client, "submit", arguments)
        assert set(retried) == {"job"}
        assert set(retried["job"]) == JOB_KEYS
        assert retried["job"]["id"] != source["id"]
        assert retried["job"]["from_job"] == source["id"]
        done = await _wait(client, retried["job"]["id"])
        assert done["job"]["state"] == "succeeded", done
        unknown = await _call(client, "submit", {**arguments, "target": "missing"})
        assert unknown["error"]["code"] == "invalid_request"
        assert "codex-primary" in unknown["error"]["message"]


@pytest.mark.asyncio
async def test_cancel_and_answer_return_job_or_compact_error(daemon):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        cancelled = await _call(client, "cancel", {"job_id": job_id})
        assert set(cancelled) == {"job", "cancel_status"}
        assert cancelled["cancel_status"] == "already_terminal"
        assert set(cancelled["job"]) == JOB_KEYS
        answered = await _call(client, "answer", {"job_id": job_id, "answer": "yes"})
        assert answered["error"]["code"] == "invalid_state"
        missing = await _call(client, "wait", {"job_ids": ["missing"], "timeout_s": 0})
        assert missing["error"]["code"] == "unknown_job"


@pytest.mark.asyncio
async def test_wait_error_keeps_error_envelope(daemon):
    async with _client(daemon) as client:
        response = await client.call_tool("wait", {"job_ids": ["missing"], "timeout_s": 0})
        assert response.is_error is True
        assert {"code", "message", "next_action"} <= set(json.loads(response.content[0].text))
        assert response.structured_content is None


@pytest.mark.parametrize(
    ("state", "error"),
    [("failed", MODEL_REJECTED), ("interrupted", "daemon stopped"), ("failed", "e" * 2000)],
    ids=["target-fatal", "interrupted", "at-the-cap"],
)
@pytest.mark.asyncio
async def test_wait_returns_the_whole_stored_error_of_a_terminal_job(daemon, state, error):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        _store_outcome(daemon, job_id, state=state, error=error)
        waited = await _wait(client, job_id)
        assert waited["job"]["state"] == state
        assert waited["failure_kind"] == "target_fatal"
        assert waited["result"] == ""
        assert waited["error"] == error


@pytest.mark.asyncio
async def test_wait_error_is_null_for_a_job_that_is_not_terminal(daemon):
    async with _client(daemon) as client:
        job = await _submit(client, daemon, "E2E_MODE=block E2E_READY_NAME=blocked")
        await asyncio.to_thread(contract_conftest.wait_for_file, daemon.ready_file("blocked"), 30)
        running = await _wait(client, job["id"], 0)
        assert running["job"]["state"] == "running"
        assert running["error"] is None
        await _call(client, "cancel", {"job_id": job["id"]})
        cancelled = await _wait(client, job["id"])
        stored = daemon.query_db("SELECT error FROM jobs WHERE id = ?", (job["id"],))[0]["error"]
        assert cancelled["job"]["state"] == "cancelled"
        assert stored
        assert cancelled["error"] == stored


@pytest.mark.asyncio
async def test_wait_error_redacts_secrets(daemon):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        _store_outcome(daemon, job_id, error="login failed, api_key=sk-live-secret-value")
        error = (await _wait(client, job_id))["error"]
        assert "sk-live-secret-value" not in error
        assert error.startswith("login failed, api_key=")
        # A secret that starts beyond twice the cap. A cut before the redaction would leave the prefix "sk-a".
        _store_outcome(daemon, job_id, error=("sk-" + "a" * 495 + " ") * 9)
        error = (await _wait(client, job_id))["error"]
        assert "sk-a" not in error
        assert not error.endswith(ERROR_CUT_MARKER)


@pytest.mark.parametrize(
    "error",
    ["e" * 2001, "e" * 100_000, '"' * 100_000, chr(0xE9) * 100_000, chr(0x4E2D) * 100_000, chr(1) * 100_000],
    ids=["one-over-the-cap", "ascii", "quote", "two-byte", "three-byte", "control"],
)
@pytest.mark.asyncio
async def test_wait_error_longer_than_the_cap_is_cut_inside_the_response_limit(daemon, error):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        _store_outcome(daemon, job_id, error=error)
        response = await client.call_tool("wait", {"job_ids": [job_id], "timeout_s": 10})
        assert not response.is_error
        assert _envelope_bytes(response) < MAX_RESPONSE_BYTES - ENVELOPE_MARGIN_BYTES
        cut = json.loads(response.content[0].text)["error"]
        assert 0 < len(cut) <= 2000
        assert cut.endswith(ERROR_CUT_MARKER)
        assert cut.startswith(error[:10])
        if error == "e" * 2001:
            assert len(cut) == 2000


@pytest.mark.parametrize(
    ("unit", "attempt_count"),
    [('"', 6), ("e", 6), ("e", 8)],
    ids=["quote-heavy-6-attempts", "ascii-6-attempts", "ascii-8-attempts"],
)
@pytest.mark.asyncio
async def test_wait_error_shrinks_to_fit_a_response_with_many_attempts(daemon, unit, attempt_count):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        _store_outcome(daemon, job_id, error=unit * 100_000)
        _store_attempts(daemon, job_id, attempt_count)
        response = await client.call_tool("wait", {"job_ids": [job_id], "timeout_s": 10})
        assert not response.is_error, response.content[0].text
        assert _envelope_bytes(response) < MAX_RESPONSE_BYTES
        payload = json.loads(response.content[0].text)
        assert len(payload["attempts"]) == attempt_count
        assert payload["error"]
        assert len(payload["error"]) < 2000
        assert payload["error"].endswith(ERROR_CUT_MARKER)
        assert payload["result"] == ""


@pytest.mark.asyncio
async def test_wait_still_returns_response_too_large_when_the_attempts_alone_do_not_fit(daemon):
    async with _client(daemon) as client:
        job_id = await _finished_job(client, daemon)
        _store_outcome(daemon, job_id, error="e" * 100_000)
        _store_attempts(daemon, job_id, 18)
        response = await client.call_tool("wait", {"job_ids": [job_id], "timeout_s": 10})
        assert response.is_error
        assert json.loads(response.content[0].text)["code"] == "response_too_large"


def _progress_signal_and_reply(daemon, arguments: dict) -> dict:
    """Publish progress while an event stream is open, and require the progress signal on that stream."""
    stream = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=15)
    try:
        stream.request("GET", "/dashboard/api/events")
        events = stream.getresponse()
        assert events.readline().startswith(b": connected")
        reply = _bb_rpc(daemon, "tools/call", {"name": "publish_progress", "arguments": arguments})
        while True:
            line = events.readline()
            assert line, "the event stream ended"
            if line.startswith(b"data:") and json.loads(line[5:]) == {"job_id": "", "kind": "progress"}:
                return json.loads(reply["content"][0]["text"])
    finally:
        stream.close()


@pytest.mark.asyncio
async def test_publish_progress_updates_board_without_writing_projects_and_validates_inputs(daemon, tmp_path):
    root = daemon.repo
    subdirectory = root / "pkg"
    subdirectory.mkdir()
    plain = tmp_path / "plain"
    plain.mkdir()
    steps = [
        {"title": "Read code", "status": "done"},
        {"title": "Implement tool", "status": "in_progress"},
    ]
    ok = _progress_signal_and_reply(daemon, {"path": str(subdirectory), "title": "Phase 3", "steps": steps})
    assert ok == {"ok": True}
    assert daemon.query_db("SELECT * FROM projects") == []
    snapshots = daemon.http_request("GET", "/dashboard/api/overview").json()["coordinator_progress"]
    assert len(snapshots) == 1
    assert snapshots[0]["repo_root"] == root.resolve().as_posix()
    assert snapshots[0]["title"] == "Phase 3"
    assert snapshots[0]["steps"] == steps

    async with _client(daemon) as client:
        missing = {"path": str(plain / "missing"), "title": "Phase 3", "steps": steps}
        outside = await _call(client, "publish_progress", missing)
        assert outside["error"]["code"] == "invalid_path"
        assert daemon.query_db("SELECT * FROM projects") == []

        many = [{"title": f"S{i}", "status": "pending"} for i in range(13)]
        for bad_args in (
            {"title": "   "},
            {"title": "t" * 81},
            {"title": "bad\ntitle"},
            {"steps": []},
            {"steps": many},
            {"steps": [{"title": "S", "status": "running"}]},
            {"steps": [{"title": "S", "status": "pending", "extra": "x"}]},
            {"steps": [{"title": "   ", "status": "pending"}]},
            {"steps": [{"title": "s" * 81, "status": "pending"}]},
            {"steps": [{"title": "s" + chr(0), "status": "pending"}]},
        ):
            arguments = {"path": str(root), "title": "Phase 3", "steps": steps, **bad_args}
            bad = await _call(client, "publish_progress", arguments)
            assert bad["error"]["code"] == "invalid_request", bad_args


def test_blackbox_tool_list_is_byte_identical_to_the_frozen_tool_list(daemon):
    served = _bb_rpc(daemon, "tools/list")["tools"]
    fields = ("name", "title", "description", "inputSchema", "outputSchema", "annotations")
    served = [{key: tool[key] for key in fields if key in tool} for tool in served]
    # The fixture is sorted by name. The order of the served list is not part of the contract.
    served.sort(key=lambda tool: tool["name"])
    expected = FIXTURE["tools"]
    assert [tool["name"] for tool in served] == [tool["name"] for tool in expected]
    assert len(served) == 10
    for wire, frozen in zip(served, expected, strict=True):
        assert wire == frozen, wire["name"]
        assert json.dumps(wire, sort_keys=True, ensure_ascii=False).encode("utf-8") == json.dumps(
            frozen, sort_keys=True, ensure_ascii=False
        ).encode("utf-8")


def test_blackbox_tool_list_carries_the_cache_hint_and_initialize_the_instructions(daemon):
    listed = _bb_rpc(daemon, "tools/list")
    assert listed["ttlMs"] == 300000
    assert listed["cacheScope"] == "private"
    body = {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "bb", "version": "1"}},
    }
    response = daemon.http_request("POST", "/mcp", body=body, headers={
        "Accept": "application/json, text/event-stream", "Content-Type": "application/json",
    })
    assert response.status == 200
    text = response.body.decode("utf-8")
    if response.headers["content-type"].startswith("text/event-stream"):
        text = next(
            line.removeprefix("data:").strip() for line in text.splitlines()
            if line.startswith("data:") and line.removeprefix("data:").strip()
        )
    result = json.loads(text)["result"]
    assert result["instructions"] == FIXTURE["instructions"]
    assert result["serverInfo"]["name"] == "refract"
    assert result["serverInfo"]["title"] == "Refract job queue"


@pytest.mark.asyncio
async def test_blackbox_the_error_boundary_returns_refract_errors_and_keeps_serving(daemon):
    async with daemon.mcp_session() as session:
        async def call(name, arguments):
            response = await session.call_tool(name, arguments)
            return response.is_error, json.loads(response.content[0].text)

        failed, payload = await call("submit", {"path": str(daemon.repo), "workflow": "x"})
        assert failed
        assert payload["code"] == "invalid_request"
        assert payload["message"] == "submit no longer accepts workflow."
        assert payload["next_action"] == "Pass agent instead of workflow. Call list for the agent names."
        for name, arguments in (
            ("list", {}),
            ("list", {"path": str(daemon.repo), "extra": 1}),
            ("list", {"path": 7}),
            ("wait", {"job_ids": ["a"], "timeout_s": 3601}),
            ("cancel", {"job_id": ""}),
        ):
            failed, payload = await call(name, arguments)
            assert failed, (name, arguments)
            assert payload["code"] == "invalid_request", (name, arguments)
            assert payload["message"] == "Tool arguments are invalid."
        failed, payload = await call("nope", {})
        assert failed
        # Python mcp 2.3.0 words the unknown-tool error so that the boundary reports an internal error.
        assert payload["code"] == "internal_error"
        assert payload["message"].startswith("An unexpected internal error occurred. Request ID: ")
        failed, payload = await call("list", {"path": str(daemon.repo)})
        assert not failed
        assert set(payload) == {"active", "recent", "agents", "profiles"}
