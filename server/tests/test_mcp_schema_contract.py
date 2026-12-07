import json
from pathlib import Path

import pytest
from mcp.server import MCPServer
from mcp.server.mcpserver.exceptions import ToolError

from refract.api.mcp.app import INSTRUCTIONS, create_mcp
from refract.api.mcp.responses import _raw_argument_error
from refract.models import FAILURE_KINDS
from refract.runner.drivers import DriverResult
from tests.orchestration_helpers import FakeDrivers, repository
from tests.test_server import _connected_client


@pytest.mark.asyncio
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
async def test_pinned_sdk_tool_error_prefix():
    server = MCPServer("prefix-contract")

    @server.tool()
    async def rejected() -> str:
        raise ToolError("contract failure")

    with pytest.raises(ToolError) as error:
        await server.call_tool("rejected", {})
    assert str(error.value) == "Error executing tool rejected: contract failure"


TOOL_SCHEMAS = {
    "submit": ({"path", "agent", "prompt", "profile", "session", "fresh", "from_job", "target", "review_of"}, {"path"}),
    "wait": ({"job_ids", "timeout_s"}, {"job_ids"}),
    "answer": ({"job_id", "answer"}, {"job_id", "answer"}),
    "cancel": ({"job_id"}, {"job_id"}),
    "list": ({"path"}, {"path"}),
    "card_create": ({"path", "title", "body", "job_ids"}, {"path", "title"}),
    "card_move": ({"card_id", "state", "job_ids", "note"}, {"card_id", "state"}),
    "card_list": ({"path"}, {"path"}),
    "target": ({"path", "action", "scope", "id", "values"}, {"path", "action"}),
    "profile": ({"path", "action", "scope", "id", "extends", "agents"}, {"path", "action"}),
    "agent": (
        {"path", "action", "scope", "name", "description", "body", "body_path", "rules", "fallback"},
        {"path", "action"},
    ),
}
CONFIG_TOOLS = {"target", "profile", "agent"}
JOB_IDS_SCHEMA = {
    "type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 64}, "maxItems": 16, "default": [],
}
CARD_INPUT_SCHEMAS = {
    "card_create": {
        "path": {"type": "string", "minLength": 1},
        "title": {"type": "string", "minLength": 1, "maxLength": 200},
        "body": {"type": "string", "default": ""},
        "job_ids": JOB_IDS_SCHEMA,
    },
    "card_move": {
        "card_id": {"type": "string", "minLength": 1},
        "state": {"type": "string", "minLength": 1},
        "job_ids": JOB_IDS_SCHEMA,
        "note": {"type": "string", "default": ""},
    },
    "card_list": {"path": {"type": "string", "minLength": 1}},
}


def _bare(schema):
    if isinstance(schema, dict):
        return {key: _bare(value) for key, value in schema.items() if key not in {"description", "title"} or isinstance(value, dict)}
    return schema
JOB_KEYS = {"id", "project", "agent", "profile", "target_id", "session", "state", "from_job", "created_at", "updated_at"}
WAIT_JOB_KEYS = JOB_KEYS | {"route_agent"}
WAIT_KEYS = {
    "job", "result", "truncated", "result_path", "pending_question", "failure_kind", "next_target", "model",
    "duration_ms", "tokens", "attempts",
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
    return payload


class TextDrivers(FakeDrivers):
    def __init__(self, text: str = "done", outcome: str = "SUCCESS") -> None:
        super().__init__()
        self.text = text
        self.outcome = outcome

    async def execute(self, **kwargs) -> DriverResult:
        if self.outcome != "SUCCESS":
            return DriverResult(self.outcome, "", "", "backend said no", "backend_failure")
        return DriverResult("SUCCESS", "session-1", self.text, "", "", model="model-1")


@pytest.mark.asyncio
async def test_mcp_surface_is_exactly_eleven_tools_with_exact_input_schemas():
    server = create_mcp()
    tools = {tool.name: tool for tool in await server.list_tools()}
    assert set(tools) == set(TOOL_SCHEMAS)
    assert len(tools) == 11
    for name in CONFIG_TOOLS:
        hints = tools[name].annotations
        assert (hints.read_only_hint, hints.destructive_hint, hints.idempotent_hint, hints.open_world_hint) == (
            False, True, False, False,
        ), name
    assert "mask env values" in tools["target"].description
    assert "'***'" in tools["target"].description
    assert "enter the model context" not in tools["target"].description
    assert "masks env values" in INSTRUCTIONS
    assert "'***'" in INSTRUCTIONS
    assert "enter the model context" not in INSTRUCTIONS
    assert len(INSTRUCTIONS) <= 2048
    for name, (properties, required) in TOOL_SCHEMAS.items():
        schema = tools[name].input_schema
        assert set(schema["properties"]) == properties, name
        assert set(schema.get("required", [])) == required, name
        assert _raw_argument_error(schema, {**{key: "x" for key in required}, "unknown": 1}), name
    assert tools["submit"].input_schema["properties"]["fresh"]["default"] is None
    assert tools["submit"].input_schema["properties"]["review_of"]["type"] == "array"
    assert tools["submit"].input_schema["properties"]["review_of"]["default"] == []
    assert tools["wait"].input_schema["properties"]["job_ids"]["type"] == "array"
    assert tools["wait"].input_schema["properties"]["timeout_s"]["default"] == 3600
    assert tools["answer"].input_schema["properties"]["answer"]["maxLength"] == 8192
    for name, properties in CARD_INPUT_SCHEMAS.items():
        assert _bare(tools[name].input_schema["properties"]) == properties, name
        assert tools[name].input_schema["properties"].get("job_ids", {"maxItems": 16})["maxItems"] == 16


def test_failure_kinds_match_design():
    assert set(FAILURE_KINDS) == {
        "cancelled", "circuit_open", "context_overflow", "request_fatal", "target_fatal", "transient",
    }


@pytest.mark.asyncio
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
        submitted = await _call(client, "submit", {"path": str(subdirectory), "agent": "adviser", "prompt": "hello"})
        assert set(submitted) == {"job"}
        job = submitted["job"]
        assert set(job) == JOB_KEYS
        assert job["project"] == root.resolve().as_posix()
        assert job["from_job"] in {"", None}
        waited = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert set(waited) == WAIT_KEYS
        assert set(waited["job"]) == WAIT_JOB_KEYS
        assert waited["job"]["route_agent"] == job["agent"]
        assert waited["job"]["state"] == "succeeded"
        assert waited["job"]["target_id"] == "primary"
        assert set(waited["tokens"]) == TOKEN_KEYS
        assert waited["result"] == "done"
        assert waited["truncated"] is False
        assert waited["result_path"] is None
        assert waited["failure_kind"] is None
        assert waited["pending_question"] is None
        assert waited["model"] == "model-1"
        relisted = await _call(client, "list", {"path": str(root)})
        assert [item["id"] for item in relisted["recent"]] == [job["id"]]
        assert set(relisted["recent"][0]) == JOB_KEYS


@pytest.mark.asyncio
async def test_submit_outside_git_is_invalid_path(tmp_path, monkeypatch):
    plain = tmp_path / "plain"
    plain.mkdir()
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        submitted = await _call(client, "submit", {"path": str(plain), "agent": "adviser", "prompt": "hello"})
        assert submitted["error"]["code"] == "invalid_path"
        listed = await _call(client, "list", {"path": str(plain)})
        assert listed["error"]["code"] == "invalid_path"


@pytest.mark.asyncio
async def test_long_result_is_truncated_with_full_text_at_result_path(tmp_path, monkeypatch):
    root = repository(tmp_path)
    full = "x" * 100_000
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(full)
        job = (await _call(client, "submit", {"path": str(root), "agent": "adviser", "prompt": "long"}))["job"]
        waited = await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        assert waited["truncated"] is True
        assert 0 < len(waited["result"]) < len(full)
        assert full.startswith(waited["result"])
        assert Path(waited["result_path"]).read_text(encoding="utf-8") == full


@pytest.mark.asyncio
async def test_failed_job_reports_transient_kind_and_submit_from_job_returns_new_job(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers(outcome="RETRYABLE")
        source = (await _call(client, "submit", {"path": str(root), "agent": "adviser", "prompt": "fail"}))["job"]
        failed = await _call(client, "wait", {"job_ids": [source["id"]], "timeout_s": 10})
        assert failed["job"]["state"] == "failed"
        assert failed["failure_kind"] == "transient"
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
async def test_cancel_and_answer_return_job_or_compact_error(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        runtime.drivers = TextDrivers()
        job = (await _call(client, "submit", {"path": str(root), "agent": "adviser", "prompt": "hi"}))["job"]
        await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})
        cancelled = await _call(client, "cancel", {"job_id": job["id"]})
        assert set(cancelled) == {"job", "cancel_status"}
        assert cancelled["cancel_status"] == "already_terminal"
        assert set(cancelled["job"]) == JOB_KEYS
        answered = await _call(client, "answer", {"job_id": job["id"], "answer": "yes"})
        assert answered["error"]["code"] == "invalid_state"
        missing = await _call(client, "wait", {"job_ids": ["missing"], "timeout_s": 0})
        assert missing["error"]["code"] == "unknown_job"
