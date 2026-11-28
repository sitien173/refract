"""Tests for the Git root step that `resolve_project` and the TUI share."""

from __future__ import annotations

from pathlib import Path

import pytest

from refract.runner.projects import git_root
from refract.runtime import OrchestrationError
from tests.orchestration_helpers import repository


@pytest.mark.parametrize("child", ["", "src/deep"], ids=["root", "subdirectory"])
def test_git_root_returns_the_resolved_repository_root(tmp_path: Path, child: str) -> None:
    root = repository(tmp_path)
    start = root / child
    start.mkdir(parents=True, exist_ok=True)
    assert git_root(start) == root.resolve()
    assert git_root(str(start)) == root.resolve()


def test_git_root_outside_git_raises_invalid_path(tmp_path: Path) -> None:
    outside = tmp_path / "plain"
    outside.mkdir()
    with pytest.raises(OrchestrationError) as raised:
        git_root(outside)
    assert raised.value.code == "invalid_path"
    assert str(raised.value) == "Project path is not inside a Git repository."
    assert raised.value.next_action == "Pass a path inside the project's Git repository."
