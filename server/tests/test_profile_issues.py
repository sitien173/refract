"""Tolerant profile loading: a bad entry or profile is an issue, and writes stay strict."""

from __future__ import annotations

import os
from pathlib import Path

import pytest

from refract import cli
from refract.config import DaemonConfig, TargetSelection, load_config, load_project_config
from refract.config.load import load_config_bytes
from refract.config.write import (
    CommitError,
    commit_global,
    project_config_path,
    revision,
    validate_global,
    validate_project,
)

HEAD = """schema_version = 4

[daemon]
default_profile = "b"

[[targets]]
id = "t1"
backend = "codex"

[[targets]]
id = "t2"
backend = "pi"

[profiles.b]
worker-implement = "t1"
adviser = "t2"
"""

V3_HINT = "implement -> worker-implement"


def _text(profiles: str) -> str:
    return HEAD + "\n" + profiles


def _load(tmp_path: Path, profiles: str) -> DaemonConfig:
    path = tmp_path / "config.toml"
    path.write_text(_text(profiles), encoding="utf-8")
    return load_config(path)


def _project(tmp_path: Path, base: DaemonConfig, text: str) -> DaemonConfig:
    root = tmp_path / "project"
    (root / ".refract").mkdir(parents=True, exist_ok=True)
    (root / ".refract" / "config.toml").write_text(text, encoding="utf-8")
    return load_project_config(root, base)


def _locs(config: DaemonConfig) -> list[tuple[str | int, ...]]:
    return [issue.loc for issue in dict.fromkeys(config.profile_issues.values())]


_ENTRY_CASES = {
    "invalid-key": ('Bad = "t1"', "Bad", "invalid_agent_name", ("profiles", "a", "Bad")),
    "v3-key": ('implement = "t1"', "implement", "invalid_agent_name", ("profiles", "a", "implement")),
    "unknown-target": ('x = "zzz"', "x", "unknown_target", ("profiles", "a", "x", "targets", 0)),
    "duplicate-target": (
        'x = ["t1", "t1"]', "x", "duplicate_selection_target", ("profiles", "a", "x", "targets", 1)
    ),
    "bad-timeout": (
        'x = { targets = ["t1"], timeout_s = -1 }', "x", "greater_than_equal",
        ("profiles", "a", "x", "timeout_s"),
    ),
    "bad-reasoning-case": (
        'x = { targets = ["t1"], reasoning = "HIGH" }', "x", "invalid_reasoning",
        ("profiles", "a", "x", "reasoning"),
    ),
    "bad-reasoning-unknown": (
        'x = { targets = ["t1"], reasoning = "turbo" }', "x", "invalid_reasoning",
        ("profiles", "a", "x", "reasoning"),
    ),
    "bad-reasoning-whitespace": (
        'x = { targets = ["t1"], reasoning = " high " }', "x", "invalid_reasoning",
        ("profiles", "a", "x", "reasoning"),
    ),
    "bad-reasoning-type": (
        'x = { targets = ["t1"], reasoning = 5 }', "x", "string_type",
        ("profiles", "a", "x", "reasoning"),
    ),
    "bad-strategy-unknown": (
        'x = { targets = ["t1"], strategy = "random" }', "x", "invalid_strategy",
        ("profiles", "a", "x", "strategy"),
    ),
    "bad-strategy-empty": (
        'x = { targets = ["t1"], strategy = "" }', "x", "invalid_strategy",
        ("profiles", "a", "x", "strategy"),
    ),
    "bad-strategy-case": (
        'x = { targets = ["t1"], strategy = "ROUND-ROBIN" }', "x", "invalid_strategy",
        ("profiles", "a", "x", "strategy"),
    ),
    "bad-strategy-type": (
        'x = { targets = ["t1"], strategy = 5 }', "x", "string_type",
        ("profiles", "a", "x", "strategy"),
    ),
    "bad-shape": ("x = 5", "x", "model_type", ("profiles", "a", "x")),
}


@pytest.mark.parametrize(
    ("entry", "agent", "code", "loc"), list(_ENTRY_CASES.values()), ids=list(_ENTRY_CASES)
)
def test_entry_issue_removes_only_that_entry(tmp_path, entry, agent, code, loc) -> None:
    config = _load(tmp_path, f'[profiles.a]\nadviser = "t1"\n{entry}\n')

    issue = config.profile_issues[("a", agent)]
    assert (issue.code, issue.loc) == (code, loc)
    assert list(config.profile_issues) == [("a", agent)]
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",), 0)}
    assert set(config.profiles["b"]) == {"worker-implement", "adviser"}


@pytest.mark.parametrize(
    ("settings", "code", "message", "hint"),
    [
        *(
            (
                f'strategy = "weighted", weights = {{ t1 = {weight} }}',
                "invalid_weight",
                "Profile agent has invalid weights",
                "Use an integer of at least 1 for each target weight.",
            )
            for weight in ("0", "-1", "true", "1.0", '"1"')
        ),
        (
            'strategy = "weighted", weights = { t2 = 3 }',
            "unknown_weight_target",
            "Profile agent weights reference an unselected target",
            "Use only target identifiers listed in targets.",
        ),
        *(
            (
                settings,
                "weights_strategy_mismatch",
                "Profile agent weights require the weighted strategy",
                "Set strategy to weighted or remove weights.",
            )
            for settings in ('strategy = "round-robin", weights = { t1 = 3 }', "weights = {}")
        ),
    ],
    ids=["zero", "negative", "bool", "float", "string", "unselected", "round-robin", "default"],
)
def test_invalid_weights_drop_only_that_entry(
    tmp_path: Path, settings: str, code: str, message: str, hint: str,
) -> None:
    config = _load(
        tmp_path,
        f'[profiles.a]\nadviser = "t1"\nx = {{ targets = ["t1"], {settings} }}\n',
    )

    assert list(config.profile_issues) == [("a", "x")]
    issue = config.profile_issues[("a", "x")]
    assert issue.code == code
    assert issue.loc == ("profiles", "a", "x", "weights")
    assert (issue.msg, issue.hint) == (message, hint)
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",))}
    assert set(config.profiles["b"]) == {"worker-implement", "adviser"}


@pytest.mark.parametrize("legacy", ["implement", "review", "consult", "other"])
def test_v3_key_issue_keeps_the_rename_hint(tmp_path, legacy) -> None:
    config = _load(tmp_path, f'[profiles.a]\nadviser = "t1"\n{legacy} = "t1"\n')

    assert V3_HINT in config.profile_issues[("a", legacy)].hint


@pytest.mark.parametrize(
    "raw_reasoning",
    ['"HIGH"', '"turbo"', '" high "'],
    ids=["uppercase", "unknown", "whitespace"],
)
def test_invalid_reasoning_entry_produces_fixed_message_and_keeps_other_entries(
    tmp_path, raw_reasoning: str
) -> None:
    config = _load(
        tmp_path,
        f'[profiles.a]\nadviser = "t1"\n'
        f'code-review = {{ targets = ["t1"], reasoning = {raw_reasoning} }}\n',
    )

    assert list(config.profile_issues) == [("a", "code-review")]
    issue = config.profile_issues[("a", "code-review")]
    assert issue.code == "invalid_reasoning"
    assert issue.loc == ("profiles", "a", "code-review", "reasoning")
    assert issue.msg == "Profile agent has invalid reasoning"
    assert raw_reasoning.strip('"') not in issue.msg
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",), 0)}


@pytest.mark.parametrize("raw_reasoning", ["5", "true"], ids=["int", "bool"])
def test_non_string_reasoning_entry_reports_reasoning_message(
    tmp_path, raw_reasoning: str
) -> None:
    config = _load(
        tmp_path,
        f'[profiles.a]\nadviser = "t1"\n'
        f'code-review = {{ targets = ["t1"], reasoning = {raw_reasoning} }}\n',
    )

    issue = config.profile_issues[("a", "code-review")]
    assert issue.code == "string_type"
    assert issue.loc == ("profiles", "a", "code-review", "reasoning")
    assert issue.msg == "Profile agent reasoning must be a string"
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",), 0)}


@pytest.mark.parametrize(
    "raw_strategy",
    ['"random"', '""', '"ROUND-ROBIN"', '" round-robin "'],
    ids=["unknown", "empty", "uppercase", "whitespace"],
)
def test_invalid_strategy_entry_produces_fixed_message_and_keeps_other_entries(
    tmp_path, raw_strategy: str
) -> None:
    config = _load(
        tmp_path,
        f'[profiles.a]\nadviser = "t1"\n'
        f'code-review = {{ targets = ["t1"], strategy = {raw_strategy} }}\n',
    )

    assert list(config.profile_issues) == [("a", "code-review")]
    issue = config.profile_issues[("a", "code-review")]
    assert issue.code == "invalid_strategy"
    assert issue.loc == ("profiles", "a", "code-review", "strategy")
    assert issue.msg == "Profile agent has invalid strategy"
    for strategy in ("quota-first", "round-robin", "quota-balanced", "weighted", "least-active"):
        assert strategy in issue.hint
    raw_value = raw_strategy.strip('"')
    if raw_value:
        assert raw_value not in issue.msg
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",), 0)}


@pytest.mark.parametrize("raw_strategy", ["5", "true"], ids=["int", "bool"])
def test_non_string_strategy_entry_reports_strategy_message(
    tmp_path, raw_strategy: str
) -> None:
    config = _load(
        tmp_path,
        f'[profiles.a]\nadviser = "t1"\n'
        f'code-review = {{ targets = ["t1"], strategy = {raw_strategy} }}\n',
    )

    issue = config.profile_issues[("a", "code-review")]
    assert issue.code == "string_type"
    assert issue.loc == ("profiles", "a", "code-review", "strategy")
    assert issue.msg == "Profile agent strategy must be a string"
    assert config.profiles["a"] == {"adviser": TargetSelection(("t1",), 0)}


def test_cycle_removes_only_the_profiles_in_it(tmp_path) -> None:
    config = _load(
        tmp_path,
        '[profiles.a]\nextends = "c"\n\n[profiles.c]\nextends = "a"\n\n'
        '[profiles.x]\nextends = "a"\n\n[profiles.ok]\nadviser = "t1"\n',
    )

    assert set(config.profiles) == {"b", "ok"}
    assert {name for name, agent in config.profile_issues if agent is None} == {"a", "c", "x"}


def test_unknown_parent_removes_the_chain_below_it(tmp_path) -> None:
    config = _load(
        tmp_path, '[profiles.a]\nextends = "nope"\n\n[profiles.x]\nextends = "a"\nadviser = "t1"\n'
    )

    assert set(config.profiles) == {"b"}
    assert config.profile_issues[("x", None)] == config.profile_issues[("a", None)]
    assert config.profile_issues[("a", None)].loc == ("profiles", "a", "extends")


def test_empty_profile_removes_it_and_each_child(tmp_path) -> None:
    config = _load(tmp_path, '[profiles.a]\n\n[profiles.x]\nextends = "a"\nadviser = "t1"\n')

    assert set(config.profiles) == {"b"}
    assert config.profile_issues[("a", None)].code == "empty_profile"
    assert config.profile_issues[("x", None)].loc == ("profiles", "a")


def test_child_inherits_the_parent_entry_issue_with_the_parent_loc(tmp_path) -> None:
    config = _load(
        tmp_path,
        '[profiles.a]\nadviser = "t1"\nx = "zzz"\n\n[profiles.c]\nextends = "a"\n',
    )

    assert config.profile_issues[("c", "x")] == config.profile_issues[("a", "x")]
    assert config.profile_issues[("c", "x")].loc[:2] == ("profiles", "a")
    assert set(config.profiles["c"]) == {"adviser"}


def test_child_that_maps_the_agent_again_uses_its_own_entry(tmp_path) -> None:
    config = _load(
        tmp_path,
        '[profiles.a]\nadviser = "t1"\nx = "zzz"\n\n[profiles.c]\nextends = "a"\nx = "t2"\n',
    )

    assert ("c", "x") not in config.profile_issues
    assert config.profiles["c"]["x"] == TargetSelection(("t2",), 0)


def test_child_entry_issue_hides_the_parent_route(tmp_path) -> None:
    config = _load(tmp_path, '[profiles.c]\nextends = "b"\nadviser = "zzz"\n\n[profiles.d]\nextends = "c"\n')

    assert set(config.profiles["c"]) == {"worker-implement"}
    assert set(config.profiles["d"]) == {"worker-implement"}
    assert set(config.profile_issues) == {("c", "adviser"), ("d", "adviser")}


def test_clean_config_has_no_profile_issues(tmp_path) -> None:
    assert _load(tmp_path, "").profile_issues == {}


@pytest.mark.parametrize(
    ("text", "code"),
    [
        (HEAD.replace('default_profile = "b"', 'default_profile = "zzz"'), "unknown_default_profile"),
        (HEAD + "[[[", "toml_syntax"),
        (HEAD.replace("schema_version = 4", "schema_version = 3"), "literal_error"),
        (HEAD.replace('default_profile = "b"', "default_profile = 5"), "string_type"),
        (HEAD.replace('[[targets]]\nid = "t2"', '[[targets]]\nid = "t1"'), "duplicate_target"),
        (HEAD.replace('backend = "pi"', 'backend = "nope"'), "literal_error"),
    ],
    ids=["default-profile", "toml-syntax", "schema-version", "daemon-section", "duplicate-target", "targets-section"],
)
def test_whole_config_errors_still_fail_the_load(tmp_path, text, code) -> None:
    path = tmp_path / "config.toml"
    path.write_text(text, encoding="utf-8")

    with pytest.raises(ValueError) as caught:
        load_config(path)

    assert code in {issue.code for issue in caught.value.issues}


def test_default_profile_with_a_profile_issue_still_loads(tmp_path) -> None:
    text = _text('[profiles.a]\nextends = "nope"\n').replace('default_profile = "b"', 'default_profile = "a"')
    path = tmp_path / "config.toml"
    path.write_text(text, encoding="utf-8")

    config = load_config(path)

    assert "a" not in config.profiles
    assert ("a", None) in config.profile_issues


_PROJECT_BASE = _text('[profiles.keep]\nadviser = "t1"\nx = "zzz"\n')


def test_project_entry_issue_leaves_base_profiles_alone(tmp_path) -> None:
    base = _load(tmp_path, '[profiles.keep]\nadviser = "t1"\n')
    merged = _project(tmp_path, base, '[profiles.p]\nadviser = "t1"\nBad = "t1"\n')

    assert merged.profiles["keep"] == base.profiles["keep"]
    assert merged.profiles["p"] == {"adviser": TargetSelection(("t1",), 0)}
    assert merged.profile_issues[("p", "Bad")].loc == ("profiles", "p", "Bad")
    assert base.profile_issues == {}


def test_broken_project_profile_hides_the_base_profile_of_the_same_name(tmp_path) -> None:
    base = _load(tmp_path, "")
    merged = _project(tmp_path, base, '[profiles.b]\nextends = "nope"\n')

    assert "b" not in merged.profiles
    assert merged.profile_issues[("b", None)].loc == ("profiles", "b", "extends")


def test_project_cycle_removes_only_the_cycle(tmp_path) -> None:
    base = _load(tmp_path, "")
    merged = _project(tmp_path, base, '[profiles.a]\nextends = "c"\n\n[profiles.c]\nextends = "a"\n')

    assert set(merged.profiles) == {"b"}
    assert {name for name, agent in merged.profile_issues if agent is None} == {"a", "c"}


def test_project_child_inherits_the_base_entry_issue(tmp_path) -> None:
    path = tmp_path / "config.toml"
    path.write_text(_PROJECT_BASE, encoding="utf-8")
    base = load_config(path)
    merged = _project(tmp_path, base, '[profiles.p]\nextends = "keep"\n')

    assert merged.profile_issues[("p", "x")] == base.profile_issues[("keep", "x")]
    assert set(merged.profiles["p"]) == {"adviser"}


def test_project_child_of_a_broken_base_profile_gets_its_issue(tmp_path) -> None:
    base = _load(tmp_path, '[profiles.a]\nextends = "nope"\n')
    merged = _project(tmp_path, base, '[profiles.p]\nextends = "a"\nadviser = "t1"\n')

    assert "p" not in merged.profiles
    assert merged.profile_issues[("p", None)] == base.profile_issues[("a", None)]


# Writes stay strict.

_WRITE_CASES = {
    "entry-invalid-key": '[profiles.a]\nadviser = "t1"\nBad = "t1"\n',
    "entry-v3-key": '[profiles.a]\nadviser = "t1"\nimplement = "t1"\n',
    "entry-unknown-target": '[profiles.a]\nadviser = "zzz"\n',
    "entry-duplicate-target": '[profiles.a]\nadviser = ["t1", "t1"]\n',
    "entry-bad-timeout": '[profiles.a]\nadviser = { targets = ["t1"], timeout_s = -1 }\n',
    "entry-bad-reasoning": '[profiles.a]\nadviser = { targets = ["t1"], reasoning = "turbo" }\n',
    "entry-bad-strategy": '[profiles.a]\nadviser = { targets = ["t1"], strategy = "random" }\n',
    "entry-bad-shape": "[profiles.a]\nadviser = 5\n",
    "profile-cycle": '[profiles.a]\nextends = "c"\n\n[profiles.c]\nextends = "a"\n',
    "profile-unknown-parent": '[profiles.a]\nextends = "nope"\n',
    "profile-empty": "[profiles.a]\n",
}


@pytest.fixture
def global_path() -> Path:
    path = Path(os.environ["REFRACT_HOME"]) / "config.toml"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(_text("").encode())
    return path


@pytest.mark.parametrize("profiles", list(_WRITE_CASES.values()), ids=list(_WRITE_CASES))
def test_validate_global_rejects_each_profile_issue_with_the_loader_loc(global_path, profiles) -> None:
    data = _text(profiles).encode()
    expected = [issue.loc for issue in dict.fromkeys(load_config_bytes(data, global_path).profile_issues.values())]

    issues = validate_global(data, global_path, [])

    assert expected
    assert [issue.loc for issue in issues] == expected
    assert all(issue.loc[:2] == ("profiles", "a") for issue in issues)


@pytest.mark.parametrize("profiles", list(_WRITE_CASES.values()), ids=list(_WRITE_CASES))
def test_commit_global_refuses_each_profile_issue(global_path, profiles) -> None:
    before = global_path.read_bytes()

    with pytest.raises(CommitError) as caught:
        commit_global(global_path, _text(profiles).encode(), revision(global_path) or "", [])

    assert caught.value.code == "invalid"
    assert caught.value.issues
    assert global_path.read_bytes() == before


@pytest.mark.parametrize("profiles", list(_WRITE_CASES.values()), ids=list(_WRITE_CASES))
def test_validate_project_rejects_each_profile_issue(global_path, tmp_path, profiles) -> None:
    issues = validate_project(tmp_path / "repo", profiles.encode())

    assert issues
    assert all(issue.loc[:2] == ("profiles", "a") for issue in issues)


def test_validate_project_ignores_issues_that_the_global_file_already_has(global_path, tmp_path) -> None:
    global_path.write_bytes(_text('[profiles.keep]\nadviser = "t1"\nx = "zzz"\n').encode())

    assert validate_project(tmp_path / "repo", b'[profiles.p]\nadviser = "t2"\n') == []


def test_validate_global_reports_a_project_profile_issue_with_the_project_prefix(global_path, tmp_path) -> None:
    root = tmp_path / "repo"
    path = project_config_path(root)
    path.parent.mkdir(parents=True)
    path.write_text('[profiles.p]\nadviser = "zzz"\n', encoding="utf-8")

    issues = validate_global(_text("").encode(), global_path, [root])

    assert [issue.loc[:2] for issue in issues] == [("project", root.as_posix())]
    assert issues[0].loc[2:4] == ("profiles", "p")


# Doctor


def test_doctor_lists_profile_issues_and_fails(tmp_path, monkeypatch) -> None:
    monkeypatch.setattr(cli.shutil, "which", lambda name: f"/bin/{name}")
    config = _load(tmp_path, '[profiles.a]\nadviser = "t1"\nx = "zzz"\n\n[profiles.c]\nextends = "nope"\n')

    payload, code = cli.doctor_report(config)

    assert code == 1
    assert payload["profile_issues"] == [
        {"profile": "c", "agent": "", "loc": "profiles.c.extends", "message": "Profile extends unknown parent"},
        {"profile": "a", "agent": "x", "loc": "profiles.a.x.targets.0", "message": "Profile agent has invalid targets"},
    ]


def test_doctor_passes_when_there_are_no_profile_issues(tmp_path, monkeypatch) -> None:
    monkeypatch.setattr(cli.shutil, "which", lambda name: f"/bin/{name}")

    payload, code = cli.doctor_report(_load(tmp_path, ""))

    assert payload["profile_issues"] == []
    assert code == 0
