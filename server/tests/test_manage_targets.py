"""Unit tests for the `target` config tool: env masking and `***` keep-value writes."""

from __future__ import annotations

import asyncio
import json
from dataclasses import replace
from pathlib import Path

import pytest

from refract.api.mcp.manage_targets import run_target, target_view
from refract.config import TargetConfig, load_config, load_project_config
from refract.models import OrchestrationError
from refract.runtime import Runtime
from tests.orchestration_helpers import config, repository

GLOBAL = """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"
env = { GLOBAL_ONLY = "global-secret", SHARED = "global-shared", EMPTY = "" }

[[targets]]
id = "plain"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
"""


@pytest.fixture
def runtime(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("REFRACT_HOME", str(home))
    path = home / "config.toml"
    path.write_text(GLOBAL, encoding="utf-8")
    instance = Runtime(replace(config(home), config_path=path))
    yield instance
    asyncio.run(instance.close())


def test_target_view_masks_every_env_value_and_keeps_keys() -> None:
    target = TargetConfig(id="t", backend="codex", env={"API_KEY": "secret-1", "EMPTY": ""})
    assert target_view(target)["env"] == {"API_KEY": "***", "EMPTY": "***"}
    assert target_view(TargetConfig(id="empty", backend="codex"))["env"] == {}


def test_target_list_and_get_mask_env_values_in_global_and_project_scope(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    project_file = Path(project.root) / ".refract" / "config.toml"
    project_file.parent.mkdir(parents=True)
    project_file.write_text(
        '[[targets]]\nid = "primary"\nenv = { SHARED = "project-shared", LOCAL = "project-secret" }\n',
        encoding="utf-8",
    )

    global_list = run_target(runtime, project, "list", "global", "", None)
    global_get = run_target(runtime, project, "get", "global", "primary", None)
    project_list = run_target(runtime, project, "list", "project", "", None)
    project_get = run_target(runtime, project, "get", "project", "primary", None)

    expected_global = {"GLOBAL_ONLY": "***", "SHARED": "***", "EMPTY": "***"}
    expected_project = {"GLOBAL_ONLY": "***", "SHARED": "***", "EMPTY": "***", "LOCAL": "***"}
    assert next(t for t in global_list["targets"] if t["id"] == "primary")["env"] == expected_global
    assert global_get["target"]["env"] == expected_global
    assert next(t for t in project_list["targets"] if t["id"] == "primary")["env"] == expected_project
    assert project_get["target"]["env"] == expected_project

    serialized = json.dumps([global_list, global_get, project_list, project_get])
    for secret in ("global-secret", "global-shared", "project-shared", "project-secret"):
        assert secret not in serialized


def test_global_target_edit_keeps_masked_keys_replaces_literals_and_drops_omitted(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    result = run_target(
        runtime,
        project,
        "edit",
        "global",
        "primary",
        {"env": {"GLOBAL_ONLY": "***", "EMPTY": "***", "SHARED": "updated-shared", "ADDED": "new-val"}},
    )

    assert result["target"]["env"] == {
        "GLOBAL_ONLY": "***",
        "EMPTY": "***",
        "SHARED": "***",
        "ADDED": "***",
    }
    assert "global-secret" not in json.dumps(result)
    assert "updated-shared" not in json.dumps(result)
    assert "new-val" not in json.dumps(result)

    reloaded = load_config(runtime.config.config_path)
    primary = next(t for t in reloaded.targets if t.id == "primary")
    assert primary.env == {
        "GLOBAL_ONLY": "global-secret",
        "EMPTY": "",
        "SHARED": "updated-shared",
        "ADDED": "new-val",
    }


def test_project_target_edit_keeps_project_masked_keys_and_rejects_global_only_masked_key(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    project_file = Path(project.root) / ".refract" / "config.toml"

    added = run_target(
        runtime,
        project,
        "add",
        "project",
        "primary",
        {"env": {"SHARED": "project-shared", "LOCAL": "project-local"}},
    )
    assert added["target"]["env"] == {
        "GLOBAL_ONLY": "***",
        "SHARED": "***",
        "EMPTY": "***",
        "LOCAL": "***",
    }
    assert "project-shared" not in json.dumps(added)
    assert "project-local" not in json.dumps(added)

    edited = run_target(
        runtime,
        project,
        "edit",
        "project",
        "primary",
        {"env": {"SHARED": "***", "LOCAL": "project-local-2", "EXTRA": "project-extra"}},
    )
    assert edited["target"]["env"] == {
        "GLOBAL_ONLY": "***",
        "SHARED": "***",
        "EMPTY": "***",
        "LOCAL": "***",
        "EXTRA": "***",
    }
    raw_project = project_file.read_text(encoding="utf-8")
    assert "project-shared" in raw_project
    assert "project-local-2" in raw_project
    assert "project-extra" in raw_project
    assert "GLOBAL_ONLY" not in raw_project
    assert "global-secret" not in raw_project

    effective = load_project_config(Path(project.root), load_config(runtime.config.config_path))
    assert next(t for t in effective.targets if t.id == "primary").env == {
        "GLOBAL_ONLY": "global-secret",
        "EMPTY": "",
        "SHARED": "project-shared",
        "LOCAL": "project-local-2",
        "EXTRA": "project-extra",
    }

    before_reject = project_file.read_bytes()
    with pytest.raises(OrchestrationError) as caught:
        run_target(
            runtime,
            project,
            "edit",
            "project",
            "primary",
            {"env": {"GLOBAL_ONLY": "***", "LOCAL": "should-not-write"}},
        )
    assert caught.value.code == "invalid_request"
    assert caught.value.next_action
    assert project_file.read_bytes() == before_reject


def test_target_add_rejects_masked_env_in_global_and_project_scope(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    assert runtime.config.config_path is not None
    before_global = runtime.config.config_path.read_bytes()
    project_file = Path(project.root) / ".refract" / "config.toml"

    with pytest.raises(OrchestrationError) as global_caught:
        run_target(
            runtime,
            project,
            "add",
            "global",
            "extra",
            {"backend": "codex", "env": {"API_KEY": "***"}},
        )
    assert global_caught.value.code == "invalid_request"
    assert global_caught.value.next_action
    assert runtime.config.config_path.read_bytes() == before_global

    with pytest.raises(OrchestrationError) as project_caught:
        run_target(
            runtime,
            project,
            "add",
            "project",
            "primary",
            {"env": {"GLOBAL_ONLY": "***"}},
        )
    assert project_caught.value.code == "invalid_request"
    assert project_caught.value.next_action
    assert not project_file.exists()


def test_target_edit_rejects_masked_key_missing_from_written_file(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    assert runtime.config.config_path is not None
    before = runtime.config.config_path.read_bytes()

    with pytest.raises(OrchestrationError) as missing_key:
        run_target(
            runtime,
            project,
            "edit",
            "global",
            "primary",
            {"model": "should-not-write", "env": {"GLOBAL_ONLY": "***", "MISSING": "***"}},
        )
    assert missing_key.value.code == "invalid_request"
    assert missing_key.value.next_action
    assert runtime.config.config_path.read_bytes() == before

    with pytest.raises(OrchestrationError) as no_env_table:
        run_target(
            runtime,
            project,
            "edit",
            "global",
            "plain",
            {"env": {"MISSING": "***"}},
        )
    assert no_env_table.value.code == "invalid_request"
    assert no_env_table.value.next_action
    assert runtime.config.config_path.read_bytes() == before


def test_target_write_rejects_refract_token_env_key(runtime: Runtime, tmp_path: Path) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    assert runtime.config.config_path is not None
    before = runtime.config.config_path.read_bytes()
    project_file = Path(project.root) / ".refract" / "config.toml"

    with pytest.raises(OrchestrationError) as global_caught:
        run_target(runtime, project, "edit", "global", "primary", {"env": {"REFRACT_TOKEN": "tok"}})
    assert global_caught.value.code == "config_invalid"
    assert runtime.config.config_path.read_bytes() == before

    with pytest.raises(OrchestrationError) as project_caught:
        run_target(runtime, project, "add", "project", "primary", {"env": {"REFRACT_TOKEN": "tok"}})
    assert project_caught.value.code == "config_invalid"
    assert not project_file.exists()


def test_target_edit_null_and_non_dict_env_preserve_contract(
    runtime: Runtime, tmp_path: Path
) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    assert runtime.config.config_path is not None

    with pytest.raises(OrchestrationError) as bad_type:
        run_target(runtime, project, "edit", "global", "primary", {"env": ["not-a-dict"]})
    assert bad_type.value.code == "config_invalid"

    cleared = run_target(runtime, project, "edit", "global", "primary", {"env": None})
    assert cleared["target"]["env"] == {}
    reloaded = load_config(runtime.config.config_path)
    assert next(t for t in reloaded.targets if t.id == "primary").env == {}
