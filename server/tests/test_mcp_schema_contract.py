import asyncio
import json
from pathlib import Path
from types import SimpleNamespace
from typing import get_args

import pytest
from mcp.server import MCPServer
from mcp.server.mcpserver.exceptions import ToolError

from refract.api.mcp import tools
from refract.api.mcp.app import INSTRUCTIONS, create_mcp
from refract.api.mcp.responses import (
    ENVELOPE_MARGIN_BYTES,
    ERROR_CUT_MARKER,
    MAX_RESPONSE_BYTES,
    RefractError,
    _raw_argument_error,
    cap_error_text,
    envelope_bytes,
)
from refract.models import ERROR_CODES, FAILURE_KINDS
from refract.runner.drivers import DriverResult
from refract.store.database import Database
from tests.contract import conftest as contract_conftest
from tests.orchestration_helpers import BlockingDrivers, FakeDrivers, repository
from tests.test_server import _connected_client

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_argument_guard_uses_registered_input_schema():
    server = create_mcp()

    @server.tool()
    async def new_tool(new_argument: str, enabled: bool = False) -> str:
        return new_argument

    tool = next(tool for tool in await server.list_tools() if tool.name == "new_tool")
    assert not _raw_argument_error(tool.input_schema, {"new_argument": "value", "enabled": True})
    assert _raw_argument_error(tool.input_schema, {"new_argument": "value", "unknown": 1})
    assert _raw_argument_error(tool.input_schema, {"new_argument": 1})
    assert _raw_argument_error(tool.input_schema, {"new_argument": "value", "enabled": 1})


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_pinned_sdk_tool_error_prefix():
    server = MCPServer("prefix-contract")

    @server.tool()
    async def rejected() -> str:
        raise ToolError("contract failure")

    with pytest.raises(ToolError) as error:
        await server.call_tool("rejected", {})
    assert str(error.value) == "Error executing tool rejected: contract failure"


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
        {"path", "slug", "op", "phase", "label", "base", "target", "expected", "paths", "source", "from_phase"},
        {"path", "slug", "op"},
    ),
    "open_host_job": ({"path", "session", "phase", "agent", "model", "prompt"}, {"path", "session", "phase", "agent", "model", "prompt"}),
    "close_host_job": ({"job_id", "state", "result", "error"}, {"job_id", "state"}),
}
JOB_KEYS = {
    "id", "project", "agent", "profile", "target_id", "session", "state", "from_job", "reasoning", "phase",
    "created_at", "updated_at",
}
ATTEMPT_KEYS = {
    "seq", "reason", "target", "backend", "model", "reasoning", "state", "failure_kind",
    "started_at", "finished_at", "duration_ms", "replay_safe", "tokens",
}
WAIT_JOB_KEYS = JOB_KEYS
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


class TextDrivers(FakeDrivers):
    def __init__(self, text: str = "done", outcome: str = "SUCCESS", error: str = "backend said no") -> None:
        super().__init__()
        self.text = text
        self.outcome = outcome
        self.error = error

    async def execute(self, **kwargs) -> DriverResult:
        if self.outcome != "SUCCESS":
            return DriverResult(self.outcome, "", "", self.error, "backend_failure")
        return DriverResult("SUCCESS", "session-1", self.text, "", "", model="model-1")


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_surface_is_exactly_twelve_tools_with_exact_input_schemas():
    server = create_mcp()
    tools = {tool.name: tool for tool in await server.list_tools()}
    assert set(tools) == set(TOOL_SCHEMAS)
    assert len(tools) == 12
    assert "unknown_card" not in get_args(ERROR_CODES)
    assert len(INSTRUCTIONS) <= 2048
    for name, (properties, required) in TOOL_SCHEMAS.items():
        schema = tools[name].input_schema
        assert set(schema["properties"]) == properties, name
        assert set(schema.get("required", [])) == required, name
        assert _raw_argument_error(schema, {**{key: "x" for key in required}, "unknown": 1}), name
    assert tools["submit"].input_schema["properties"]["fresh"]["default"] is None
    assert tools["submit"].input_schema["properties"]["review_of"]["type"] == "array"
    assert tools["submit"].input_schema["properties"]["review_of"]["default"] == []
    assert tools["submit"].input_schema["properties"]["reasoning"]["type"] == "string"
    assert tools["submit"].input_schema["properties"]["reasoning"]["default"] == ""
    assert tools["submit"].input_schema["properties"]["reasoning"]["description"]
    assert tools["submit"].input_schema["properties"]["phase"]["default"] is None
    assert tools["board_write"].input_schema["properties"]["op"]["enum"] == [
        "create", "state", "phase", "claims", "release", "debt_add", "debt_remove",
    ]
    assert tools["board_post"].input_schema["properties"]["kind"]["enum"] == [
        "prompt", "note", "journal", "review", "message", "decision", "result", "question", "answer",
    ]
    assert tools["board_read"].input_schema["properties"]["limit"]["default"] == 50
    assert tools["board_read"].input_schema["properties"]["post_ids"]["type"] == "array"
    assert tools["board_read"].input_schema["properties"]["post_ids"]["default"] == []
    assert tools["board_read"].input_schema["properties"]["view"]["enum"] == ["", "journal"]
    assert tools["board_read"].input_schema["properties"]["view"]["default"] == ""
    assert tools["checkpoint"].input_schema["properties"]["op"]["enum"] == ["capture", "diff", "restore", "pull"]
    assert tools["checkpoint"].input_schema["properties"]["source"]["enum"] == ["checkout", "workspace"]
    assert tools["checkpoint"].input_schema["properties"]["source"]["default"] == "checkout"
    assert tools["checkpoint"].input_schema["properties"]["from_phase"]["default"] is None
    assert {"type": "integer", "minimum": 1} in tools["checkpoint"].input_schema["properties"]["from_phase"]["anyOf"]
    assert tools["checkpoint"].input_schema["properties"]["paths"]["default"] == []
    assert tools["open_host_job"].input_schema["properties"]["agent"]["enum"] == ["worker", "review"]
    assert tools["open_host_job"].input_schema["properties"]["phase"]["minimum"] == 1
    assert tools["close_host_job"].input_schema["properties"]["state"]["enum"] == ["succeeded", "failed", "cancelled"]
    assert tools["close_host_job"].input_schema["properties"]["result"]["default"] == ""
    assert tools["close_host_job"].input_schema["properties"]["error"]["default"] == ""
    assert "reasoning" in tools["submit"].description
    assert "target, fresh, and reasoning" in tools["submit"].description
    assert tools["wait"].input_schema["properties"]["job_ids"]["type"] == "array"
    assert tools["wait"].input_schema["properties"]["timeout_s"]["default"] == 3600
    assert tools["answer"].input_schema["properties"]["answer"]["maxLength"] == 8192
    assert tools["answer"].input_schema["properties"]["question_id"]["default"] == ""
    assert tools["publish_progress"].input_schema["properties"]["steps"]["type"] == "array"
    assert "publish_progress" in INSTRUCTIONS


@pytest.mark.python_only
def test_failure_kinds_match_design():
    assert set(FAILURE_KINDS) == {
        "cancelled", "circuit_open", "context_overflow", "request_fatal", "target_fatal", "transient",
    }


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_list_submit_wait_from_subdirectory_returns_exact_v3_fields(tmp_path, monkeypatch):
    root = repository(tmp_path)
    subdirectory = root / "pkg"
    subdirectory.mkdir()
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers()
        listed = await _call(client, "list", {"path": str(subdirectory)})
        assert set(listed) == {"active", "recent", "agents", "profiles"}
        assert listed["active"] == []
        assert listed["recent"] == []
        submitted = await _call(client, "submit", {"path": str(subdirectory), "agent": "advise", "prompt": "hello"})
        assert set(submitted) == {"job"}
        job = submitted["job"]
        assert set(job) == JOB_KEYS
        assert job["project"] == root.resolve().as_posix()
        assert job["from_job"] in {"", None}
        assert job["phase"] is None
        waited = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert set(waited) == WAIT_KEYS
        assert set(waited["job"]) == WAIT_JOB_KEYS
        assert waited["job"]["state"] == "succeeded"
        assert waited["job"]["target_id"] == "primary"
        assert set(waited["tokens"]) == TOKEN_KEYS
        assert waited["result"] == "done"
        assert waited["truncated"] is False
        assert waited["result_path"] is None
        assert waited["failure_kind"] is None
        assert waited["error"] is None
        assert waited["pending_question"] is None
        assert waited["steps"] is None
        assert waited["model"] == "model-1"
        assert waited["job"]["reasoning"] == ""
        assert len(waited["attempts"]) == 1
        assert set(waited["attempts"][0]) == ATTEMPT_KEYS
        assert waited["attempts"][0]["reasoning"] == ""
        relisted = await _call(client, "list", {"path": str(root)})
        assert [item["id"] for item in relisted["recent"]] == [job["id"]]
        assert set(relisted["recent"][0]) == JOB_KEYS


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_list_accepts_a_directory_outside_git_and_a_missing_path_is_invalid_path(tmp_path, monkeypatch):
    plain = tmp_path / "plain"
    plain.mkdir()
    missing = plain / "missing"
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        listed = await _call(client, "list", {"path": str(plain)})
        assert "error" not in listed
        assert listed["active"] == []
        submitted = await _call(client, "submit", {"path": str(missing), "agent": "advise", "prompt": "hello"})
        assert submitted["error"]["code"] == "invalid_path"
        missing_list = await _call(client, "list", {"path": str(missing)})
        assert missing_list["error"]["code"] == "invalid_path"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_long_result_is_truncated_with_full_text_at_result_path(tmp_path, monkeypatch):
    root = repository(tmp_path)
    full = "x" * 100_000
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(full)
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "long"}))["job"]
        response = await client.call_tool("wait", {"job_ids": [job["id"]], "timeout_s": 10})
        waited = json.loads(response.content[0].text)
        assert response.structured_content == waited
        assert len(json.dumps(response.model_dump(by_alias=True, mode="json", exclude_none=True), ensure_ascii=False, separators=(",", ":")).encode("utf-8")) < MAX_RESPONSE_BYTES
        assert waited["truncated"] is True
        assert 0 < len(waited["result"]) < len(full)
        assert full.startswith(waited["result"])
        assert Path(waited["result_path"]).read_text(encoding="utf-8") == full


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_failed_job_reports_transient_kind_and_submit_from_job_returns_new_job(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(outcome="RETRYABLE")
        source = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "fail"}))["job"]
        failed = await _call(client, "wait", {"job_ids": [source["id"]], "timeout_s": 10})
        assert failed["job"]["state"] == "failed"
        assert failed["failure_kind"] == "transient"
        assert failed["error"] == "backend said no"
        assert failed["next_target"] is None
        runtime.drivers = TextDrivers()
        retried = await _call(client, "submit", {"path": str(root), "from_job": source["id"], "target": "primary"})
        assert set(retried) == {"job"}
        assert set(retried["job"]) == JOB_KEYS
        assert retried["job"]["id"] != source["id"]
        assert retried["job"]["from_job"] == source["id"]
        done = await _call(client, "wait", {"job_ids": [retried["job"]["id"]], "timeout_s": 10})
        assert done["job"]["state"] == "succeeded"
        unknown = await _call(client, "submit", {"path": str(root), "from_job": source["id"], "target": "missing"})
        assert unknown["error"]["code"] == "invalid_request"
        assert "primary" in unknown["error"]["message"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_cancel_and_answer_return_job_or_compact_error(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers()
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "hi"}))["job"]
        await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        cancelled = await _call(client, "cancel", {"job_id": job["id"]})
        assert set(cancelled) == {"job", "cancel_status"}
        assert cancelled["cancel_status"] == "already_terminal"
        assert set(cancelled["job"]) == JOB_KEYS
        answered = await _call(client, "answer", {"job_id": job["id"], "answer": "yes"})
        assert answered["error"]["code"] == "invalid_state"
        missing = await _call(client, "wait", {"job_ids": ["missing"], "timeout_s": 0})
        assert missing["error"]["code"] == "unknown_job"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_error_keeps_error_envelope(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        response = await client.call_tool("wait", {"job_ids": ["missing"], "timeout_s": 0})
        assert response.is_error is True
        assert {"code", "message", "next_action"} <= set(json.loads(response.content[0].text))
        assert response.structured_content is None


MODEL_REJECTED = "The 'gpt-x' model is not supported when using Codex with a ChatGPT account."


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_returns_stored_error_for_target_fatal_job(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(outcome="TARGET_FATAL", error=MODEL_REJECTED)
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "fail"}))["job"]
        failed = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert failed["job"]["state"] == "failed"
        assert failed["failure_kind"] == "target_fatal"
        assert failed["result"] == ""
        assert failed["error"] == MODEL_REJECTED


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_error_is_null_for_a_job_that_is_not_terminal(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = BlockingDrivers()
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "block"}))["job"]
        await asyncio.wait_for(runtime.drivers.started.wait(), timeout=10)
        running = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert running["job"]["state"] == "running"
        assert running["error"] is None
        await _call(client, "cancel", {"job_id": job["id"]})
        cancelled = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        stored = runtime.database.job(job["id"])
        assert cancelled["job"]["state"] == "cancelled"
        assert stored is not None
        assert stored.result.error
        assert cancelled["error"] == stored.result.error


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_error_redacts_secrets(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(outcome="TARGET_FATAL", error="login failed, api_key=sk-live-secret-value")
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "fail"}))["job"]
        failed = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert "sk-live-secret-value" not in failed["error"]
        assert failed["error"].startswith("login failed, api_key=")


@pytest.mark.parametrize(
    "unit",
    ["e", '"', "\u00e9", "\u4e2d", "\x01"],
    ids=["ascii", "quote", "two-byte", "three-byte", "control"],
)
@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_error_longer_than_the_cap_is_cut_inside_the_response_limit(tmp_path, monkeypatch, unit):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(outcome="TARGET_FATAL", error=unit * 100_000)
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "fail"}))["job"]
        response = await client.call_tool("wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert not response.is_error
        text = response.content[0].text
        assert envelope_bytes(text) < MAX_RESPONSE_BYTES - ENVELOPE_MARGIN_BYTES
        error = json.loads(text)["error"]
        assert 0 < len(error) <= 2000
        assert error.endswith(ERROR_CUT_MARKER)
        assert error.startswith(unit * 10)


@pytest.mark.python_only
def test_cap_error_text_keeps_a_short_error_whole():
    assert cap_error_text("backend said no") == "backend said no"
    assert cap_error_text("e" * 2000) == "e" * 2000


@pytest.mark.python_only
def test_cap_error_text_cuts_at_the_character_cap_and_marks_the_cut():
    capped = cap_error_text("e" * 2001)
    assert len(capped) == 2000
    assert capped.endswith(ERROR_CUT_MARKER)
    assert capped.startswith("e" * 100)


class _NoQuestions:
    @staticmethod
    async def pending(job_id: str) -> None:
        return None


async def _stored_job_response(
    tmp_path: Path, *, state: str = "failed", error: str = "", attempt_count: int = 1,
) -> dict:
    """The wait payload of a job stored in `state` with `attempt_count` closed attempts."""
    database = Database(tmp_path / "refract.db")
    try:
        database.upsert_project(project_id="p", root="/p")
        database.create_job(
            job_id="j", project_id="p", agent="advise", profile="b", prompt="x", plan_json="{}", session="s",
        )
        database.start_job("j")
        for number in range(attempt_count):
            attempt_id = database.begin_attempt("j", "primary", "initial" if number == 0 else "retry")
            assert attempt_id is not None
            if number < attempt_count - 1:
                database.finish_attempt(attempt_id, "failed", failure_kind="transient", replay_safe=True, model="m")
        database.finish_job("j", state, error=error, failure_kind="target_fatal", target="primary", model="m")
        job = database.job("j")
        assert job is not None
        runtime = SimpleNamespace(database=database, ask_registry=_NoQuestions())
        text = await tools._job_response(runtime, job, attempts=True)
    finally:
        database.close()
    assert envelope_bytes(text) < MAX_RESPONSE_BYTES
    return json.loads(text)


@pytest.mark.parametrize(
    ("unit", "attempt_count"),
    [('"', 6), ("e", 16), ("e", 17)],
    ids=["quote-heavy-6-attempts", "ascii-16-attempts", "ascii-17-attempts"],
)
@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_error_shrinks_to_fit_a_response_with_many_attempts(tmp_path, unit, attempt_count):
    payload = await _stored_job_response(tmp_path, error=unit * 100_000, attempt_count=attempt_count)
    assert len(payload["attempts"]) == attempt_count
    assert payload["error"]
    assert len(payload["error"]) <= 2000
    assert payload["error"].endswith(ERROR_CUT_MARKER)
    assert payload["result"] == ""


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_still_returns_response_too_large_when_the_attempts_alone_do_not_fit(tmp_path):
    with pytest.raises(RefractError) as raised:
        await _stored_job_response(tmp_path, error="e" * 100_000, attempt_count=18)
    assert raised.value.code == "response_too_large"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_wait_returns_stored_error_for_an_interrupted_job(tmp_path):
    payload = await _stored_job_response(tmp_path, state="interrupted", error="daemon stopped")
    assert payload["job"]["state"] == "interrupted"
    assert payload["error"] == "daemon stopped"


@pytest.mark.python_only
def test_cap_error_text_redacts_a_secret_that_starts_beyond_twice_the_cap():
    # 8 whole tokens fill 3992 characters, so a 4000-character slice would end in the unredacted prefix "sk-aaaaa".
    capped = cap_error_text(("sk-" + "a" * 495 + " ") * 9)
    assert "sk-a" not in capped
    assert not capped.endswith(ERROR_CUT_MARKER)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_publish_progress_updates_board_without_writing_projects_and_validates_inputs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = repository(tmp_path)
    subdirectory = root / "pkg"
    subdirectory.mkdir()
    plain = tmp_path / "plain"
    plain.mkdir()
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        steps = [
            {"title": "Read code", "status": "done"},
            {"title": "Implement tool", "status": "in_progress"},
        ]
        with runtime.hub.subscribe() as sub:
            ok = await _call(
                client,
                "publish_progress",
                {"path": str(subdirectory), "title": "Phase 3", "steps": steps},
            )
            assert ok == {"ok": True}
            assert await sub.wait(1.0)
            assert ("", "progress") in sub.drain()

        assert runtime.database.projects() == []
        snapshots = runtime.progress_board.snapshots()
        assert len(snapshots) == 1
        assert snapshots[0]["repo_root"] == root.resolve().as_posix()
        assert snapshots[0]["title"] == "Phase 3"
        assert snapshots[0]["steps"] == steps

        outside = await _call(
            client,
            "publish_progress",
            {"path": str(plain / "missing"), "title": "Phase 3", "steps": steps},
        )
        assert outside["error"]["code"] == "invalid_path"
        assert runtime.database.projects() == []

        for bad_args in (
            {"path": str(root), "title": "   ", "steps": steps},
            {"path": str(root), "title": "t" * 81, "steps": steps},
            {"path": str(root), "title": "bad\ntitle", "steps": steps},
            {"path": str(root), "title": "Phase 3", "steps": []},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": f"S{i}", "status": "pending"} for i in range(13)]},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": "S", "status": "running"}]},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": "S", "status": "pending", "extra": "x"}]},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": "   ", "status": "pending"}]},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": "s" * 81, "status": "pending"}]},
            {"path": str(root), "title": "Phase 3", "steps": [{"title": "s\x00", "status": "pending"}]},
        ):
            bad = await _call(client, "publish_progress", bad_args)
            assert bad["error"]["code"] == "invalid_request", bad_args


# ---- black-box tests: the daemon of tests/contract/conftest.py runs as a subprocess (Python or REFRACT_BIN) ----------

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
    return response.json()["result"] if not response.headers["content-type"].startswith("text/event-stream") else None


def test_blackbox_tool_list_is_byte_identical_to_the_python_tool_list(daemon):
    async def python_tools():
        return [
            tool.model_dump(by_alias=True, mode="json", exclude_none=True) for tool in await create_mcp().list_tools()
        ]

    expected = asyncio.run(python_tools())
    served = _bb_rpc(daemon, "tools/list")["tools"]
    fields = ("name", "title", "description", "inputSchema", "outputSchema", "annotations")
    served = [{key: tool[key] for key in fields if key in tool} for tool in served]
    expected = [{key: tool[key] for key in fields if key in tool} for tool in expected]
    # The Python list order follows the import order of the tool modules, which differs between processes.
    served.sort(key=lambda tool: tool["name"])
    expected.sort(key=lambda tool: tool["name"])
    assert [tool["name"] for tool in served] == [tool["name"] for tool in expected]
    assert len(served) == 12
    for wire, python in zip(served, expected, strict=True):
        assert wire == python, wire["name"]
        assert json.dumps(wire, sort_keys=True, ensure_ascii=False).encode("utf-8") == json.dumps(
            python, sort_keys=True, ensure_ascii=False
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
    assert result["instructions"] == INSTRUCTIONS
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
