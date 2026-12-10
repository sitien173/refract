"""Contract tests for the target, profile, and agent tools against a real daemon process."""

from __future__ import annotations

import tempfile
import tomllib
from pathlib import Path
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job

PLACEHOLDER = "replace-me"


async def _call(daemon: ContractDaemon, session: Any, tool: str, **arguments: Any) -> dict[str, Any]:
    return await call_tool_json(session, tool, {"path": str(daemon.repo), **arguments})


def _global_bytes(daemon: ContractDaemon) -> bytes:
    return daemon.config_path.read_bytes()


def _same_but_for_trailing_blank_lines(daemon: ContractDaemon, before: bytes) -> bool:
    return _global_bytes(daemon).rstrip() == before.rstrip()


def _project_file(daemon: ContractDaemon) -> Path:
    return daemon.repo / ".refract" / "config.toml"


def _temp_file(name: str, data: bytes) -> Path:
    directory = Path(tempfile.mkdtemp(prefix="refract-body-"))
    path = directory / name
    path.write_bytes(data)
    return path


# target


@pytest.mark.asyncio
async def test_target_list_and_get_return_every_field_and_the_profiles_that_route_to_it(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        listed = await _call(daemon, session, "target", action="list")
        got = await _call(daemon, session, "target", action="get", id="claude-primary")
        missing = await _call(daemon, session, "target", action="get", id="nope")

    assert listed["truncated"] is False
    first = next(item for item in listed["targets"] if item["id"] == "claude-primary")
    assert set(first) == {
        "id", "backend", "model", "reasoning", "backend_profile", "system_prompt", "args", "max_concurrency", "retry", "env",
    }
    assert first["retry"] == {"attempts": 2, "codes": ["service_error"], "patterns": []}
    assert got["target"] == first
    assert got["profiles"] == ["contract", "fallback"]
    assert missing["code"] == "not_found"


@pytest.mark.asyncio
async def test_target_add_edit_and_delete_change_the_global_file_and_keep_a_backup(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        added = await _call(
            daemon, session, "target", action="add", id="extra",
            values={"backend": "codex", "model": "m1", "env": {"API_KEY": PLACEHOLDER}, "args": ["--flag"]},
        )
        added_global = tomllib.loads(_global_bytes(daemon).decode("utf-8"))
        duplicate = await _call(daemon, session, "target", action="add", id="extra", values={"backend": "codex"})
        edited = await _call(
            daemon, session, "target", action="edit", id="extra", values={"model": "m2", "env": None, "args": None},
        )
        removed = await _call(daemon, session, "target", action="edit", id="extra", values={"model": None})
        deleted = await _call(daemon, session, "target", action="delete", id="extra")
        gone = await _call(daemon, session, "target", action="delete", id="extra")

    assert added["target"]["env"] == {"API_KEY": "***"}
    assert next(t for t in added_global["targets"] if t["id"] == "extra")["env"] == {"API_KEY": PLACEHOLDER}
    assert added["target"]["args"] == ["--flag"]
    assert added["profiles"] == []
    assert duplicate["code"] == "already_exists"
    assert (edited["target"]["model"], edited["target"]["env"], edited["target"]["args"]) == ("m2", {}, [])
    assert removed["target"]["model"] == ""
    assert deleted == {"deleted": "extra", "scope": "global"}
    assert gone["code"] == "not_found"
    assert _global_bytes(daemon) == before
    assert daemon.config_path.with_name("config.toml.bak").exists()


@pytest.mark.asyncio
async def test_target_delete_is_refused_while_a_profile_selects_it(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        refused = await _call(daemon, session, "target", action="delete", id="claude-primary")

    assert refused["code"] == "in_use"
    assert "profiles.contract.adviser" in refused["message"]
    assert _global_bytes(daemon) == before


@pytest.mark.asyncio
async def test_target_edit_that_fails_the_strict_check_writes_nothing(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        bad_backend = await _call(daemon, session, "target", action="add", id="x", values={"backend": "nope"})
        bad_type = await _call(daemon, session, "target", action="edit", id="claude-primary", values={"max_concurrency": 0})

    assert bad_backend["code"] == "config_invalid"
    assert "loc=targets." in bad_backend["message"]
    assert bad_type["code"] == "config_invalid"
    assert _global_bytes(daemon) == before


@pytest.mark.asyncio
async def test_target_rejects_bad_arguments(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        results = [
            await _call(daemon, session, "target", action="list", id="x"),
            await _call(daemon, session, "target", action="get", id="claude-primary", values={"model": "x"}),
            await _call(daemon, session, "target", action="get"),
            await _call(daemon, session, "target", action="add", id="x"),
            await _call(daemon, session, "target", action="add", id="x", values={"id": "y", "backend": "codex"}),
            await _call(daemon, session, "target", action="edit", id="claude-primary", values={"unknown": 1}),
            await _call(daemon, session, "target", action="rename", id="x"),
            await _call(daemon, session, "target", action="list", scope="user"),
        ]

    assert [result["code"] for result in results] == ["invalid_request"] * len(results)


@pytest.mark.asyncio
async def test_project_scope_refuses_a_project_config_link_that_leaves_the_checkout(
    daemon: ContractDaemon, tmp_path: Path
) -> None:
    outside = tmp_path / "outside.toml"
    outside.write_text("schema_version = 4\n", encoding="utf-8")
    (daemon.repo / ".refract").mkdir(exist_ok=True)
    try:
        _project_file(daemon).symlink_to(outside)
    except (OSError, NotImplementedError):
        pytest.skip("this process cannot create a symbolic link")
    async with daemon.mcp_session() as session:
        result = await _call(
            daemon, session, "target", action="add", scope="project", id="claude-primary", values={"env": {"MODE": "x"}},
        )

    assert result["code"] == "invalid_request"
    assert outside.read_text(encoding="utf-8") == "schema_version = 4\n"


@pytest.mark.asyncio
async def test_project_scope_target_accepts_only_env_for_a_global_target(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        added = await _call(
            daemon, session, "target", action="add", scope="project", id="claude-primary", values={"env": {"MODE": "x"}},
        )
        added_project = tomllib.loads(_project_file(daemon).read_text(encoding="utf-8"))
        shown = await _call(daemon, session, "target", action="get", scope="project", id="claude-primary")
        wrong_key = await _call(
            daemon, session, "target", action="add", scope="project", id="claude-secondary", values={"model": "m"},
        )
        not_global = await _call(
            daemon, session, "target", action="add", scope="project", id="local-only", values={"env": {"A": "b"}},
        )
        duplicate = await _call(
            daemon, session, "target", action="add", scope="project", id="claude-primary", values={"env": {"MODE": "y"}},
        )
        edited = await _call(
            daemon, session, "target", action="edit", scope="project", id="claude-primary", values={"env": {"MODE": "z"}},
        )
        edited_project = tomllib.loads(_project_file(daemon).read_text(encoding="utf-8"))
        absent = await _call(
            daemon, session, "target", action="edit", scope="project", id="claude-secondary", values={"env": {"A": "b"}},
        )
        global_view = await _call(daemon, session, "target", action="get", id="claude-primary")
        deleted = await _call(daemon, session, "target", action="delete", scope="project", id="claude-primary")

    assert added["target"]["env"] == {"MODE": "***"}
    assert added_project["targets"][0]["env"] == {"MODE": "x"}
    assert shown["target"]["env"] == {"MODE": "***"}
    assert (wrong_key["code"], not_global["code"], duplicate["code"], absent["code"]) == (
        "invalid_request", "not_found", "already_exists", "not_found",
    )
    assert edited["target"]["env"] == {"MODE": "***"}
    assert edited_project["targets"][0]["env"] == {"MODE": "z"}
    assert global_view["target"]["env"] == {}
    assert deleted == {"deleted": "claude-primary", "scope": "project"}
    assert "claude-primary" not in _project_file(daemon).read_text(encoding="utf-8")
    assert _global_bytes(daemon) == before


# profile


@pytest.mark.asyncio
async def test_profile_list_and_get_show_entries_routes_and_issues(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        listed = await _call(daemon, session, "profile", action="list")
        got = await _call(daemon, session, "profile", action="get", id="contract")
        missing = await _call(daemon, session, "profile", action="get", id="nope")

    assert listed["default"] == "contract"
    assert {item["id"] for item in listed["profiles"]} >= {"contract", "nonstream", "codex", "fallback"}
    assert got["profile"]["entries"]["adviser"] == {
        "targets": ["claude-primary", "claude-secondary"],
        "timeout_s": 30,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert got["profile"]["routes"] == got["profile"]["entries"]
    assert (got["profile"]["extends"], got["profile"]["issues"]) == (None, [])
    assert missing["code"] == "not_found"


@pytest.mark.asyncio
async def test_profile_add_edit_and_delete(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        added = await _call(
            daemon, session, "profile", action="add", id="mine", extends="contract",
            agents={"frontend": "codex-primary", "general": {"targets": ["claude-secondary"], "timeout_s": 5}},
        )
        duplicate = await _call(daemon, session, "profile", action="add", id="mine", agents={"x": "codex-primary"})
        edited = await _call(
            daemon, session, "profile", action="edit", id="mine", agents={"frontend": ["codex-primary", "claude-primary"]},
        )
        dropped = await _call(daemon, session, "profile", action="edit", id="mine", agents={"frontend": None})
        detached = await _call(daemon, session, "profile", action="edit", id="mine", extends=None, agents={"x": "codex-primary"})
        deleted = await _call(daemon, session, "profile", action="delete", id="mine")
        gone = await _call(daemon, session, "profile", action="edit", id="mine", agents={"x": "codex-primary"})

    profile = added["profile"]
    assert profile["extends"] == "contract"
    assert profile["entries"]["frontend"] == {
        "targets": ["codex-primary"],
        "timeout_s": 0,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert profile["entries"]["general"] == {
        "targets": ["claude-secondary"],
        "timeout_s": 5,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert set(profile["routes"]) == {"adviser", "worker-implement", "code-review", "general", "frontend"}
    assert duplicate["code"] == "already_exists"
    assert edited["profile"]["entries"]["frontend"]["targets"] == ["codex-primary", "claude-primary"]
    assert "frontend" not in dropped["profile"]["entries"]
    assert detached["profile"]["extends"] is None
    assert set(detached["profile"]["routes"]) == {"general", "x"}
    assert deleted == {"deleted": "mine", "scope": "global"}
    assert gone["code"] == "not_found"
    assert _same_but_for_trailing_blank_lines(daemon, before)


@pytest.mark.asyncio
async def test_profile_delete_is_refused_for_the_default_and_for_a_parent(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        default = await _call(daemon, session, "profile", action="delete", id="contract")
        await _call(daemon, session, "profile", action="add", id="child", extends="codex")
        parent = await _call(daemon, session, "profile", action="delete", id="codex")
        await _call(daemon, session, "profile", action="delete", id="child")

    assert default["code"] == "in_use"
    assert "daemon.default_profile" in default["message"]
    assert parent["code"] == "in_use"
    assert "profiles.child.extends" in parent["message"]
    assert _same_but_for_trailing_blank_lines(daemon, before)


@pytest.mark.asyncio
async def test_profile_writes_that_fail_the_strict_check_change_nothing(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        unknown_target = await _call(daemon, session, "profile", action="add", id="p", agents={"x": "zzz"})
        unknown_parent = await _call(daemon, session, "profile", action="add", id="p", extends="zzz")
        empty = await _call(daemon, session, "profile", action="add", id="p")
        bad_name = await _call(daemon, session, "profile", action="edit", id="contract", agents={"Bad": "claude-primary"})
        bad_shape = await _call(daemon, session, "profile", action="edit", id="contract", agents={"x": 5})
        nothing = await _call(daemon, session, "profile", action="edit", id="contract")

    assert [item["code"] for item in (unknown_target, unknown_parent, empty)] == ["config_invalid"] * 3
    assert "loc=profiles.p.x.targets.0" in unknown_target["message"]
    assert [item["code"] for item in (bad_name, bad_shape, nothing)] == ["invalid_request"] * 3
    assert _global_bytes(daemon) == before


@pytest.mark.asyncio
async def test_profile_list_shows_issues_and_edit_can_remove_the_bad_entry(daemon: ContractDaemon) -> None:
    broken_profile = '\n[profiles.broken]\nadviser = "codex-primary"\nBad = "codex-primary"\n'
    daemon.config_path.write_text(daemon.config_path.read_text(encoding="utf-8") + broken_profile, encoding="utf-8")
    async with daemon.mcp_session() as session:
        listed = await _call(daemon, session, "profile", action="list")
        broken = next(item for item in listed["profiles"] if item["id"] == "broken")
        fixed = await _call(daemon, session, "profile", action="edit", id="broken", agents={"Bad": None})

    assert [(issue["agent"], issue["loc"]) for issue in broken["issues"]] == [("Bad", "profiles.broken.Bad")]
    assert set(broken["routes"]) == {"adviser"}
    assert fixed["profile"]["issues"] == []


@pytest.mark.asyncio
async def test_project_scope_profile_is_written_to_the_checkout_only(daemon: ContractDaemon) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        added = await _call(
            daemon, session, "profile", action="add", scope="project", id="local", extends="contract",
            agents={"frontend": "codex-primary"},
        )
        absent = await _call(daemon, session, "profile", action="edit", scope="project", id="contract", agents={"x": "codex-primary"})
        global_list = await _call(daemon, session, "profile", action="list")
        project_list = await _call(daemon, session, "profile", action="list", scope="project")
        deleted = await _call(daemon, session, "profile", action="delete", scope="project", id="local")

    assert added["profile"]["routes"]["frontend"]["targets"] == ["codex-primary"]
    assert absent["code"] == "not_found"
    assert "local" not in {item["id"] for item in global_list["profiles"]}
    assert "local" in {item["id"] for item in project_list["profiles"]}
    assert deleted["deleted"] == "local"
    assert _global_bytes(daemon) == before


@pytest.mark.asyncio
async def test_profile_reasoning_writes_reads_and_rejects_invalid_values(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        tools = {tool.name: tool for tool in (await session.list_tools()).tools}
        profile_tool = tools["profile"]
        shape = "{targets, timeout_s, reasoning, strategy, weights}"
        assert shape in (profile_tool.description or "")
        assert shape in profile_tool.input_schema["properties"]["agents"]["description"]

        edited = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "reasoning": "high"}},
        )
        got = await _call(daemon, session, "profile", action="get", id="contract")
        after_high = _global_bytes(daemon)
        on_disk = tomllib.loads(after_high.decode("utf-8"))

        child = await _call(daemon, session, "profile", action="add", id="child-reasoning", extends="contract")
        await _call(daemon, session, "profile", action="delete", id="child-reasoning")

        after_child = _global_bytes(daemon)
        bad_value = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "reasoning": "turbo"}},
        )
        after_bad_value = _global_bytes(daemon)
        bad_type = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "reasoning": 123}},
        )
        after_bad_type = _global_bytes(daemon)
        cleared = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "reasoning": None}},
        )
        after_clear = tomllib.loads(_global_bytes(daemon).decode("utf-8"))

    expected_high = {
        "targets": ["claude-primary"],
        "timeout_s": 0,
        "reasoning": "high",
        "strategy": "quota-first",
    }
    assert edited["profile"]["entries"]["code-review"] == expected_high
    assert got["profile"]["entries"]["code-review"] == expected_high
    assert got["profile"]["routes"]["code-review"] == expected_high
    assert 'reasoning = "high"' in after_high.decode("utf-8")
    assert on_disk["profiles"]["contract"]["code-review"] == {"targets": ["claude-primary"], "reasoning": "high"}
    assert child["profile"]["routes"]["code-review"] == expected_high
    assert bad_value["code"] == "config_invalid"
    assert "loc=profiles.contract.code-review.reasoning" in bad_value["message"]
    assert after_bad_value == after_child
    assert bad_type["code"] == "invalid_request"
    assert "{targets, timeout_s, reasoning, strategy, weights}" in bad_type["message"]
    assert after_bad_type == after_child
    assert cleared["profile"]["entries"]["code-review"] == {
        "targets": ["claude-primary"],
        "timeout_s": 0,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert "reasoning" not in after_clear["profiles"]["contract"]["code-review"]


@pytest.mark.asyncio
async def test_profile_get_returns_daemon_default_strategy(daemon: ContractDaemon) -> None:
    config = daemon.config_path.read_text(encoding="utf-8")
    daemon.config_path.write_text(
        config.replace("[daemon]\n", '[daemon]\ndefault_strategy = "round-robin"\n'),
        encoding="utf-8",
    )

    async with daemon.mcp_session() as session:
        got = await _call(daemon, session, "profile", action="get", id="contract", scope="global")

    assert "profile" in got, got
    assert got["profile"]["entries"]["code-review"]["strategy"] == "round-robin"
    assert got["profile"]["routes"]["code-review"]["strategy"] == "round-robin"


@pytest.mark.asyncio
async def test_profile_strategy_writes_reads_and_rejects_invalid_values(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        edited = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "strategy": "round-robin"}},
        )
        got = await _call(daemon, session, "profile", action="get", id="contract")
        after_rr = _global_bytes(daemon)
        on_disk = tomllib.loads(after_rr.decode("utf-8"))

        child = await _call(daemon, session, "profile", action="add", id="child-strategy", extends="contract")
        await _call(daemon, session, "profile", action="delete", id="child-strategy")

        after_child = _global_bytes(daemon)
        bad_value = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "strategy": "random"}},
        )
        after_bad_value = _global_bytes(daemon)
        empty_value = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "strategy": ""}},
        )
        after_empty_value = _global_bytes(daemon)
        bad_type = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "strategy": 123}},
        )
        after_bad_type = _global_bytes(daemon)
        cleared = await _call(
            daemon,
            session,
            "profile",
            action="edit",
            id="contract",
            agents={"code-review": {"targets": ["claude-primary"], "strategy": None}},
        )
        after_clear = tomllib.loads(_global_bytes(daemon).decode("utf-8"))

    expected_rr = {
        "targets": ["claude-primary"],
        "timeout_s": 0,
        "reasoning": "",
        "strategy": "round-robin",
    }
    assert edited["profile"]["entries"]["code-review"] == expected_rr
    assert edited["profile"]["routes"]["code-review"] == expected_rr
    assert got["profile"]["entries"]["code-review"] == expected_rr
    assert got["profile"]["routes"]["code-review"] == expected_rr
    assert 'strategy = "round-robin"' in after_rr.decode("utf-8")
    assert on_disk["profiles"]["contract"]["code-review"] == {
        "targets": ["claude-primary"],
        "strategy": "round-robin",
    }
    assert child["profile"]["routes"]["code-review"] == expected_rr
    assert bad_value["code"] == "config_invalid"
    assert "loc=profiles.contract.code-review.strategy" in bad_value["message"]
    assert after_bad_value == after_child
    assert empty_value["code"] == "config_invalid"
    assert "loc=profiles.contract.code-review.strategy" in empty_value["message"]
    assert after_empty_value == after_child
    assert bad_type["code"] == "invalid_request"
    assert "{targets, timeout_s, reasoning, strategy, weights}" in bad_type["message"]
    assert after_bad_type == after_child
    expected_default = {
        "targets": ["claude-primary"],
        "timeout_s": 0,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert cleared["profile"]["entries"]["code-review"] == expected_default
    assert cleared["profile"]["routes"]["code-review"] == expected_default
    assert "strategy" not in after_clear["profiles"]["contract"]["code-review"]


@pytest.mark.asyncio
async def test_profile_weights_round_trip_and_clear(daemon: ContractDaemon) -> None:
    entry = {"targets": ["claude-primary"], "strategy": "weighted"}
    async with daemon.mcp_session() as session:
        first = await _call(
            daemon, session, "profile", action="add", id="weighted-review",
            agents={"code-review": {**entry, "weights": {"claude-primary": 2}}},
        )
        assert first.get("code") is None, first

        weights = {"claude-primary": 3}
        edited = await _call(
            daemon, session, "profile", action="edit", id="weighted-review",
            agents={"code-review": {**entry, "weights": weights}},
        )
        got = await _call(daemon, session, "profile", action="get", id="weighted-review")
        weighted_toml = _global_bytes(daemon).decode("utf-8")
        cleared = await _call(
            daemon, session, "profile", action="edit", id="weighted-review",
            agents={"code-review": entry},
        )
        cleared_toml = tomllib.loads(_global_bytes(daemon).decode("utf-8"))

    for section in ("entries", "routes"):
        assert first["profile"][section]["code-review"]["weights"] == {"claude-primary": 2}
        assert edited["profile"][section]["code-review"]["weights"] == weights
        assert got["profile"][section]["code-review"]["weights"] == weights
        assert cleared["profile"][section]["code-review"] == {
            **entry,
            "timeout_s": 0,
            "reasoning": "",
        }
    assert "weights = {claude-primary = 3}" in weighted_toml
    assert cleared_toml["profiles"]["weighted-review"]["code-review"] == entry


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("weights", "strategy", "error", "detail"),
    [
        ({"claude-primary": 0}, "weighted", "config_invalid", "invalid weights"),
        ({"claude-primary": True}, "weighted", "config_invalid", "invalid weights"),
        ({"claude-primary": None}, "weighted", "config_invalid", "invalid weights"),
        ({"claude-secondary": 2}, "weighted", "config_invalid", "reference an unselected target"),
        ({"claude-primary": 2}, "quota-first", "config_invalid", "require the weighted strategy"),
        ([2], "weighted", "invalid_request", "{targets, timeout_s, reasoning, strategy, weights}"),
        (None, "weighted", "invalid_request", "{targets, timeout_s, reasoning, strategy, weights}"),
    ],
    ids=["zero", "boolean", "null-weight", "unselected-target", "wrong-strategy", "list", "null"],
)
async def test_profile_weights_reject_invalid_values_without_writing(
    daemon: ContractDaemon, weights: object, strategy: str, error: str, detail: str,
) -> None:
    before = _global_bytes(daemon)
    async with daemon.mcp_session() as session:
        result = await _call(
            daemon, session, "profile", action="edit", id="contract",
            agents={
                "code-review": {
                    "targets": ["claude-primary"], "strategy": strategy, "weights": weights,
                },
            },
        )

    assert result["code"] == error
    assert detail in result["message"]
    if error == "config_invalid":
        assert "loc=profiles.contract.code-review.weights" in result["message"]
    assert _global_bytes(daemon) == before


# agent


async def _add_agent(daemon: ContractDaemon, session: Any, name: str = "frontend", **arguments: Any) -> dict[str, Any]:
    values = {"description": "UI work.", "body": "Build the UI.", **arguments}
    return await _call(daemon, session, "agent", action="add", name=name, **values)


@pytest.mark.asyncio
async def test_agent_add_get_edit_and_delete(daemon: ContractDaemon) -> None:
    agents_dir = daemon.home / "agents"
    async with daemon.mcp_session() as session:
        added = await _add_agent(daemon, session, rules=["testing"], fallback="worker-implement")
        duplicate = await _add_agent(daemon, session)
        got = await _call(daemon, session, "agent", action="get", name="frontend")
        edited = await _call(daemon, session, "agent", action="edit", name="frontend", description="New UI work.")
        no_fallback = await _call(daemon, session, "agent", action="edit", name="frontend", fallback=None)
        all_rules = await _call(daemon, session, "agent", action="edit", name="frontend", rules=None, body="New body.")
        got_after = await _call(daemon, session, "agent", action="get", name="frontend")
        listed = await _call(daemon, session, "agent", action="list")
        deleted = await _call(daemon, session, "agent", action="delete", name="frontend")
        gone = await _call(daemon, session, "agent", action="get", name="frontend")

    assert added["agent"] == {
        "name": "frontend", "description": "UI work.", "source": "global", "rules": ["testing"], "fallback": "worker-implement",
    }
    assert added["references"] == []
    assert duplicate["code"] == "already_exists"
    assert (got["agent"]["rules"], got["rules_in_effect"], got["body"], got["body_truncated"]) == (
        ["testing"], ["testing"], "Build the UI.", False,
    )
    assert (edited["agent"]["description"], edited["agent"]["rules"], edited["agent"]["fallback"]) == (
        "New UI work.", ["testing"], "worker-implement",
    )
    assert no_fallback["agent"]["fallback"] is None
    assert no_fallback["agent"]["rules"] == ["testing"]
    assert all_rules["agent"]["rules"] is None
    assert got_after["body"] == "New body."
    assert "testing" in got_after["rules_in_effect"]
    assert listed["invalid"] == []
    assert "frontend" in [item["name"] for item in listed["agents"]]
    assert deleted == {"deleted": "frontend", "scope": "global"}
    assert gone["code"] == "not_found"
    assert not (agents_dir / "frontend.md").exists()


@pytest.mark.asyncio
async def test_agent_get_cuts_a_long_body_to_fit_the_response_limit(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        await _add_agent(daemon, session, rules=[], body="x" * 20_000)
        got = await _call(daemon, session, "agent", action="get", name="frontend")

    assert got["body_truncated"] is True
    assert got["body_bytes"] == 20_000
    assert 0 < len(got["body"]) < 20_000


@pytest.mark.asyncio
async def test_agent_list_reports_invalid_agent_files(daemon: ContractDaemon) -> None:
    (daemon.home / "agents" / "broken.md").write_text("no frontmatter\n", encoding="utf-8")
    async with daemon.mcp_session() as session:
        listed = await _call(daemon, session, "agent", action="list")
        got = await _call(daemon, session, "agent", action="get", name="broken")

    assert [(item["loc"], item["file"].endswith("broken.md")) for item in listed["invalid"]] == [("frontmatter", True)]
    assert "broken" not in [item["name"] for item in listed["agents"]]
    assert got["code"] == "config_invalid"


@pytest.mark.asyncio
async def test_agent_invalid_input_is_refused_and_writes_nothing(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        results = {
            "unknown-rule": await _add_agent(daemon, session, rules=["nope"]),
            "self-fallback": await _add_agent(daemon, session, fallback="frontend"),
            "bad-fallback": await _add_agent(daemon, session, fallback="Bad_Name"),
            "too-long": await _add_agent(daemon, session, rules=[], body="x" * 24_001),
            "no-description": await _call(daemon, session, "agent", action="add", name="frontend", body="b"),
            "no-body": await _call(daemon, session, "agent", action="add", name="frontend", description="d"),
            "both-bodies": await _add_agent(daemon, session, body_path="/tmp/x"),
            "traversal": await _add_agent(daemon, session, name="../x"),
            "legacy": await _add_agent(daemon, session, name="implement"),
            "list-with-name": await _call(daemon, session, "agent", action="list", name="x"),
            "edit-missing": await _call(daemon, session, "agent", action="edit", name="ghost", description="d"),
            "delete-missing": await _call(daemon, session, "agent", action="delete", name="ghost"),
        }

    assert {key: value["code"] for key, value in results.items()} == {
        "unknown-rule": "config_invalid", "self-fallback": "config_invalid", "bad-fallback": "config_invalid",
        "too-long": "config_invalid", "no-description": "invalid_request", "no-body": "invalid_request",
        "both-bodies": "invalid_request", "traversal": "invalid_request", "legacy": "invalid_request",
        "list-with-name": "invalid_request", "edit-missing": "not_found", "delete-missing": "not_found",
    }
    assert "loc=rules.nope" in results["unknown-rule"]["message"]
    assert "loc=fallback" in results["self-fallback"]["message"]
    assert sorted(path.name for path in (daemon.home / "agents").iterdir() if path.suffix == ".md") == [
        "adviser.md", "code-review.md", "general.md", "worker-implement.md",
    ]
    assert not (daemon.home.parent / "x.md").exists()


@pytest.mark.asyncio
async def test_agent_body_path_reads_a_temp_file_and_rejects_bad_paths(daemon: ContractDaemon, tmp_path: Path) -> None:
    good = _temp_file("good.md", b"Body from a file.\n")
    outside = Path.home() / ".refract-contract-outside.md"
    bad_utf8 = _temp_file("bad.md", b"\xff\xfe")
    too_big = _temp_file("big.md", b"x" * 24_001)
    link = _temp_file("real.md", b"real").with_name("link.md")
    try:
        link.symlink_to(link.with_name("real.md"))
        links = True
    except (OSError, NotImplementedError):
        links = False
    async with daemon.mcp_session() as session:
        added = await _call(
            daemon, session, "agent", action="add", name="frontend", description="d", body_path=str(good), rules=[],
        )
        refused = {
            "relative": await _call(daemon, session, "agent", action="add", name="a1", description="d", body_path="good.md"),
            "outside": await _call(daemon, session, "agent", action="add", name="a2", description="d", body_path=str(outside)),
            "not-utf8": await _call(daemon, session, "agent", action="add", name="a3", description="d", body_path=str(bad_utf8)),
            "too-big": await _call(daemon, session, "agent", action="add", name="a4", description="d", body_path=str(too_big)),
            "missing": await _call(daemon, session, "agent", action="add", name="a5", description="d", body_path=str(good) + ".x"),
        }
        if links:
            refused["symlink"] = await _call(daemon, session, "agent", action="add", name="a6", description="d", body_path=str(link))

    assert added["agent"]["name"] == "frontend"
    assert (daemon.home / "agents" / "frontend.md").read_text(encoding="utf-8").endswith("Body from a file.\n")
    assert {key: value["code"] for key, value in refused.items()} == dict.fromkeys(refused, "invalid_request")
    assert not any((daemon.home / "agents" / f"a{index}.md").exists() for index in range(1, 7))


@pytest.mark.asyncio
async def test_agent_delete_is_refused_while_a_profile_key_or_a_fallback_names_it(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        await _add_agent(daemon, session, fallback="worker-implement")
        await _add_agent(daemon, session, name="reviewer", fallback="frontend")
        await _call(daemon, session, "profile", action="edit", id="contract", agents={"frontend": "claude-primary"})
        mapped = await _call(daemon, session, "agent", action="get", name="frontend")
        by_profile = await _call(daemon, session, "agent", action="delete", name="frontend")
        await _call(daemon, session, "profile", action="edit", id="contract", agents={"frontend": None})
        by_fallback = await _call(daemon, session, "agent", action="delete", name="frontend")
        await _call(daemon, session, "agent", action="delete", name="reviewer")
        freed = await _call(daemon, session, "agent", action="delete", name="frontend")

    assert mapped["agent"]["name"] == "frontend"
    assert by_profile["code"] == "in_use"
    assert "global:profiles.contract.frontend" in by_profile["message"]
    assert by_fallback["code"] == "in_use"
    assert "agents.reviewer.fallback" in by_fallback["message"]
    assert freed["deleted"] == "frontend"


@pytest.mark.asyncio
async def test_project_scope_agent_is_written_to_the_checkout_only(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        added = await _add_agent(daemon, session, name="local-agent", scope="project", rules=["testing"])
        project_list = await _call(daemon, session, "agent", action="list", scope="project")
        global_list = await _call(daemon, session, "agent", action="list")
        wrong_scope = await _call(daemon, session, "agent", action="edit", name="adviser", description="d", scope="project")
        deleted = await _call(daemon, session, "agent", action="delete", name="local-agent", scope="project")

    assert added["agent"]["source"] == "project"
    assert "local-agent" in [item["name"] for item in project_list["agents"]]
    assert "local-agent" not in [item["name"] for item in global_list["agents"]]
    assert wrong_scope["code"] == "not_found"
    assert deleted["deleted"] == "local-agent"
    assert not (daemon.repo / ".refract" / "agents" / "local-agent.md").exists()


# End to end, in one daemon process and with no restart.


@pytest.mark.asyncio
async def test_new_agent_routes_through_its_fallback_then_through_its_own_profile_entry(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        await _add_agent(daemon, session, fallback="worker-implement")
        first = await _call(daemon, session, "submit", agent="frontend", prompt="Hello through the fallback")
        first_done = await wait_for_job(session, first["job"]["id"], timeout_s=15)
        await _call(daemon, session, "profile", action="edit", id="contract", agents={"frontend": "claude-secondary"})
        second = await _call(daemon, session, "submit", agent="frontend", prompt="Hello through the direct route")
        second_done = await wait_for_job(session, second["job"]["id"], timeout_s=15)

    assert first_done["job"]["state"] == "succeeded"
    assert (first_done["job"]["agent"], first_done["job"]["route_agent"]) == ("frontend", "worker-implement")
    assert second_done["job"]["state"] == "succeeded"
    assert (second_done["job"]["agent"], second_done["job"]["route_agent"]) == ("frontend", "frontend")
    assert second_done["job"]["target_id"] == "claude-secondary"


@pytest.mark.asyncio
async def test_submit_of_an_unmapped_agent_without_a_fallback_is_agent_unrouted(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        await _add_agent(daemon, session)
        unrouted = await _call(daemon, session, "submit", agent="frontend", prompt="x")
        await _add_agent(daemon, session, name="backup", fallback="frontend")
        two_levels = await _call(daemon, session, "submit", agent="backup", prompt="x")

    assert unrouted["code"] == "agent_unrouted"
    assert two_levels["code"] == "agent_unrouted"
    assert "'frontend'" in two_levels["message"]
