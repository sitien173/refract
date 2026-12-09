"""Shared test fixtures."""

from __future__ import annotations

from pathlib import Path

import pytest


@pytest.fixture(autouse=True)
def _isolate_refract_home(tmp_path_factory, monkeypatch):
    """Keep daemon state and logs out of the developer's home directory."""
    isolated_home = tmp_path_factory.mktemp("refract-home")
    monkeypatch.setattr(Path, "home", lambda: isolated_home)
    monkeypatch.setenv("DO_NOT_TRACK", "1")
    monkeypatch.setenv("REFRACT_HOME", str(isolated_home / ".refract"))

    import urllib.request

    def reject_network(*_args, **_kwargs):
        raise AssertionError("Unexpected network access is forbidden in tests")

    monkeypatch.setattr(urllib.request, "urlopen", reject_network)


@pytest.fixture(autouse=True)
def _isolate_quota_probes(monkeypatch):
    """Block quota network and CLI probes and isolate provider credential env overrides."""
    from refract import quotas

    def reject_quota_network(*_args, **_kwargs):
        raise AssertionError("Unexpected quota network access is forbidden in tests")

    def reject_agy_usage(*_args, **_kwargs):
        raise AssertionError("Unexpected agy usage subprocess is forbidden in tests")

    monkeypatch.setattr(quotas, "_open", reject_quota_network)
    monkeypatch.setattr(quotas, "_run_agy_usage", reject_agy_usage)
    monkeypatch.delenv("CLAUDE_CONFIG_DIR", raising=False)
    monkeypatch.delenv("CODEX_HOME", raising=False)
    monkeypatch.delenv("REFRACT_QUOTA_PROBE", raising=False)


@pytest.fixture(autouse=True)
def _isolate_updater_and_notifications(monkeypatch):
    """Block release checks and desktop notifications and clear update env overrides."""
    from refract import notifications, updater

    def reject_release_network(*_args, **_kwargs):
        raise AssertionError("Unexpected update release network access is forbidden in tests")

    class _FakeNotify:
        def __init__(self, *_args, **_kwargs) -> None:
            self.application_name = ""
            self.title = ""
            self.message = ""

        def send(self, *_args, **_kwargs) -> bool:
            return True

    monkeypatch.setattr(updater, "_open_release", reject_release_network)
    monkeypatch.setattr(notifications, "Notify", _FakeNotify)
    monkeypatch.delenv("REFRACT_NO_UPDATE_CHECK", raising=False)
