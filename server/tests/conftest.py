"""Shared test fixtures."""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.harness import NO_NETWORK_ENV


@pytest.fixture(autouse=True)
def _isolate_refract_home(tmp_path_factory, monkeypatch):
    """Keep daemon state and logs out of the developer's home directory."""
    isolated_home = tmp_path_factory.mktemp("refract-home")
    monkeypatch.setattr(Path, "home", lambda: isolated_home)
    monkeypatch.setenv("REFRACT_HOME", str(isolated_home / ".refract"))


@pytest.fixture(autouse=True)
def _isolate_network_and_credentials(monkeypatch):
    """Switch off quota probes, update checks, desktop notifications, and Telegram in every process under test."""
    for name, value in NO_NETWORK_ENV.items():
        monkeypatch.setenv(name, value)
    monkeypatch.delenv("CLAUDE_CONFIG_DIR", raising=False)
    monkeypatch.delenv("CODEX_HOME", raising=False)
