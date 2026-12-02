"""Unit tests for the shared steps of the config tools."""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from refract.api.mcp.manage_common import describe_issues, fit_list, open_file
from refract.config.inspection import make_issue
from refract.models import OrchestrationError
from refract.runtime import Runtime
from tests.orchestration_helpers import config, repository

GLOBAL = """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
"""


@pytest.fixture
def runtime(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from dataclasses import replace

    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("REFRACT_HOME", str(home))
    path = home / "config.toml"
    path.write_text(GLOBAL, encoding="utf-8")
    instance = Runtime(replace(config(home), config_path=path))
    yield instance
    asyncio.run(instance.close())


def test_save_refuses_a_file_that_changed_after_it_was_read(runtime: Runtime, tmp_path: Path) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    file = open_file(runtime, project, "global")
    file.document.set_target_value("primary", "model", "m1")
    file.path.write_text(GLOBAL + "\n# changed by another writer\n", encoding="utf-8")

    with pytest.raises(OrchestrationError) as caught:
        file.save()

    assert caught.value.code == "revision_conflict"
    assert "another writer" in file.path.read_text(encoding="utf-8")


def test_save_of_an_invalid_document_is_config_invalid_and_keeps_the_file(runtime: Runtime, tmp_path: Path) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    file = open_file(runtime, project, "global")
    file.document.set_target_value("primary", "max_concurrency", 0)

    with pytest.raises(OrchestrationError) as caught:
        file.save()

    assert caught.value.code == "config_invalid"
    assert "loc=targets.0.max_concurrency" in str(caught.value)
    assert file.path.read_text(encoding="utf-8") == GLOBAL


def test_missing_project_file_opens_empty_and_is_created_on_save(runtime: Runtime, tmp_path: Path) -> None:
    project = runtime.resolve_project(str(repository(tmp_path)))
    file = open_file(runtime, project, "project")
    assert file.revision is None
    file.document.add_target({"id": "primary", "env": {"A": "b"}})

    file.save()

    assert (Path(project.root) / ".refract" / "config.toml").is_file()


def test_describe_issues_cuts_a_long_list() -> None:
    issues = [make_issue("unknown_target", ("profiles", "p", f"a{index}", "targets", 0)) for index in range(12)]

    text = describe_issues(issues)

    assert text.count("loc=") == 10
    assert text.endswith("2 more")


def test_fit_list_keeps_the_head_and_counts_the_rest() -> None:
    items = [{"text": "x" * 500} for _ in range(100)]

    payload = fit_list({"extra": 1}, "items", items)

    assert payload["extra"] == 1
    assert 0 < len(payload["items"]) < 100
    assert payload["truncated"] is True
    assert payload["omitted"] == 100 - len(payload["items"])
    assert fit_list({}, "items", items[:2]) == {"items": items[:2], "truncated": False}
