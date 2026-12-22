"""The agent names and profile issues that `list` returns."""

from __future__ import annotations

from dataclasses import replace
from pathlib import Path

from refract.api.mcp.listing import agent_names, profiles_payload
from refract.api.mcp.responses import _fits_response, _json
from refract.config.inspection import make_issue
from tests.orchestration_helpers import config


def test_agent_names_are_the_sorted_profile_keys(tmp_path: Path) -> None:
    assert agent_names(config(tmp_path / "home")) == ["advise", "general", "review", "worker"]


def test_profiles_payload_lists_each_issue(tmp_path: Path) -> None:
    issue = make_issue("unknown_target", ("profiles", "balanced", "x", "targets", 0))
    parent = make_issue("unknown_parent", ("profiles", "broken", "extends"))
    catalog = replace(
        config(tmp_path / "home"), profile_issues={("balanced", "x"): issue, ("broken", None): parent}
    )

    profiles = profiles_payload({}, catalog)["profiles"]

    assert profiles["default"] == "balanced"
    assert profiles["available"] == ["balanced"]
    assert profiles["issues"] == [
        {"profile": "balanced", "agent": "x", "loc": "profiles.balanced.x.targets.0", "msg": issue.msg},
        {"profile": "broken", "agent": None, "loc": "profiles.broken.extends", "msg": parent.msg},
    ]
    assert "issues_omitted" not in profiles


def test_profiles_payload_without_issues_has_an_empty_list(tmp_path: Path) -> None:
    assert profiles_payload({}, config(tmp_path / "home"))["profiles"]["issues"] == []


def test_profiles_payload_cuts_many_issues_to_fit_the_response_limit(tmp_path: Path) -> None:
    issues = {
        (f"profile-{index}", "agent"): make_issue("unknown_target", ("profiles", f"profile-{index}", "agent", "targets", 0))
        for index in range(500)
    }
    catalog = replace(config(tmp_path / "home"), profile_issues=issues)

    payload = profiles_payload({"agents": []}, catalog)

    shown = payload["profiles"]["issues"]
    assert 0 < len(shown) < 500
    assert payload["profiles"]["issues_omitted"] == 500 - len(shown)
    assert _fits_response(_json(payload))
