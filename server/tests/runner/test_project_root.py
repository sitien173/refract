"""Tests for the project root step that `resolve_project` uses."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from refract.runner import projects
from refract.runner.projects import git_toplevel, project_root
from refract.runtime import OrchestrationError
from tests.orchestration_helpers import repository


@pytest.mark.parametrize("child", ["", "src/deep"], ids=["root", "subdirectory"])
def test_project_root_inside_git_returns_the_resolved_repository_root(tmp_path: Path, child: str) -> None:
    root = repository(tmp_path)
    start = root / child
    start.mkdir(parents=True, exist_ok=True)
    assert project_root(start) == root.resolve()
    assert project_root(str(start)) == root.resolve()
    assert git_toplevel(start) == root.resolve()


def test_project_root_outside_git_returns_the_resolved_directory(tmp_path: Path) -> None:
    outside = tmp_path / "plain" / "deep"
    outside.mkdir(parents=True)
    assert git_toplevel(outside) is None
    assert project_root(outside) == outside.resolve()
    assert project_root(str(outside / ".." / "deep")) == outside.resolve()


def test_project_root_without_a_git_binary_returns_the_directory(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    def missing(*args: object, **kwargs: object) -> None:
        raise FileNotFoundError("git")

    monkeypatch.setattr(projects.subprocess, "run", missing)
    assert project_root(tmp_path) == tmp_path.resolve()


@pytest.mark.parametrize(
    "failure",
    [
        subprocess.TimeoutExpired(["git"], 10),
        PermissionError("denied"),
        subprocess.CompletedProcess(["git"], 128, "", "fatal: detected dubious ownership in repository"),
    ],
    ids=["timeout", "os-error", "other-git-error"],
)
def test_project_root_git_probe_failure_raises_invalid_path(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, failure: object
) -> None:
    def probe(*args: object, **kwargs: object) -> object:
        if isinstance(failure, BaseException):
            raise failure
        return failure

    monkeypatch.setattr(projects.subprocess, "run", probe)
    with pytest.raises(OrchestrationError) as raised:
        project_root(tmp_path)
    assert raised.value.code == "invalid_path"
    assert str(raised.value) == "Git could not inspect the project path."


@pytest.mark.parametrize("kind", ["file", "missing"])
def test_project_root_rejects_a_file_or_a_missing_path(tmp_path: Path, kind: str) -> None:
    target = tmp_path / "target"
    if kind == "file":
        target.write_text("x", encoding="utf-8")
    with pytest.raises(OrchestrationError) as raised:
        project_root(target)
    assert raised.value.code == "invalid_path"
    assert str(raised.value) == "Project path is not an existing directory."
    assert raised.value.next_action == "Pass an existing project directory."
