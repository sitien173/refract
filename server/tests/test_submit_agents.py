"""Submission checks for agents, seeding at runtime start, and doctor agent issues."""

from __future__ import annotations

import asyncio
import json
import uuid
from dataclasses import replace
from pathlib import Path

import pytest

from refract import cli
from refract.agents import load_catalog
from refract.config.edit import ConfigDocument, EditError
from refract.models import OrchestrationError
from refract.runtime import Runtime
from tests.orchestration_helpers import config as make_config, register_project

STARTER_AGENTS = {"worker-implement.md", "code-review.md", "adviser.md", "general.md"}
STARTER_RULES = {"testing.md", "coding-style.md", "security.md"}


@pytest.fixture
def runtime(tmp_path: Path):
    instance = Runtime(make_config(tmp_path / "home"))
    yield instance
    asyncio.run(instance.close())


@pytest.fixture
def project(runtime: Runtime, tmp_path: Path):
    root = tmp_path / "project"
    root.mkdir()
    return register_project(runtime, str(root))


def _admit(runtime: Runtime, project, agent: str, profile: str = "") -> None:
    runtime.admission.prepare(str(uuid.uuid4()), project.id, agent, "Do the task.", profile=profile)


def _error(runtime: Runtime, project, agent: str, profile: str = "") -> OrchestrationError:
    with pytest.raises(OrchestrationError) as raised:
        _admit(runtime, project, agent, profile)
    return raised.value


def test_runtime_start_seeds_starter_agents_and_rules(runtime: Runtime) -> None:
    home = runtime.config.home
    assert {path.name for path in (home / "agents").iterdir()} == STARTER_AGENTS
    assert {path.name for path in (home / "rules").iterdir()} == STARTER_RULES


def test_seeding_keeps_an_existing_directory_unchanged(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    asyncio.run(Runtime(make_config(home)).close())
    assert list((home / "agents").iterdir()) == []
    assert {path.name for path in (home / "rules").iterdir()} == STARTER_RULES


def test_submit_accepts_a_starter_agent(runtime: Runtime, project) -> None:
    _admit(runtime, project, "code-review")


def test_unknown_agent_has_its_code_and_next_action(runtime: Runtime, project) -> None:
    error = _error(runtime, project, "missing-agent")
    assert error.code == "unknown_agent"
    assert error.next_action == "Call list and choose a listed agent."


def test_unrouted_agent_has_its_code_and_next_action(runtime: Runtime, project) -> None:
    (runtime.config.home / "agents" / "custom.md").write_text(
        "---\nname: custom\ndescription: Custom agent.\n---\nBody.\n", encoding="utf-8"
    )
    error = _error(runtime, project, "custom")
    assert error.code == "agent_unrouted"
    assert error.next_action == "Choose another profile, or add the agent to the profile."


def test_invalid_agent_file_reports_path_and_loc(runtime: Runtime, project) -> None:
    path = runtime.config.home / "agents" / "general.md"
    path.write_text("---\nname: general\ndescription: x\nrules: [missing]\n---\nBody.\n", encoding="utf-8")
    error = _error(runtime, project, "general")
    assert error.code == "config_invalid"
    assert error.next_action == "Fix the file named in loc."
    assert path.as_posix() in str(error)
    assert "loc=rules.missing" in str(error)


def test_oversized_instruction_text_is_config_invalid(runtime: Runtime, project) -> None:
    (runtime.config.home / "rules" / "huge.md").write_text("x" * 24_001, encoding="utf-8")
    error = _error(runtime, project, "adviser")
    assert error.code == "config_invalid"
    assert error.next_action == "Shorten the agent or its rules."


def test_legacy_agent_file_name_is_an_issue(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    (home / "agents" / "review.md").write_text("---\nname: review\ndescription: Old.\n---\nBody.\n", encoding="utf-8")
    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert "removed workflow name" in catalog.issues[0].msg


def test_editor_rejects_a_legacy_profile_key() -> None:
    document = ConfigDocument.parse(b'schema_version = 4\n\n[profiles.base]\nworker-implement = "a"\n')
    with pytest.raises(EditError):
        document.set_profile_agent("base", "review", ["a"], None)


def test_doctor_reports_invalid_agent_files(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    bad = home / "agents" / "broken.md"
    bad.write_text("no frontmatter\n", encoding="utf-8")
    config = replace(make_config(home), targets=())
    payload, code = cli.doctor_report(config)
    assert code == 1
    assert payload["agent_issues"] == [
        {"path": bad.as_posix(), "loc": "frontmatter", "message": "Agent file must start with a closed '---' YAML frontmatter block."}
    ]
    json.dumps(payload)
