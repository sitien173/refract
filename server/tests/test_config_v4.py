from __future__ import annotations

import dataclasses
import re

import pytest

from refract.config import (
    DaemonConfig,
    LoggingConfig,
    RetryPolicy,
    TargetConfig,
    TargetSelection,
    load_config,
    load_project_config,
    resolve_target_environment,
)
from refract.runner.planning import resolve_execution_plan

_BASE = """{schema}[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"
{target_extra}

[profiles.balanced]
worker-implement = "primary"
code-review = "primary"
adviser = "primary"
{profile_extra}
{sections}
"""


def _global(
    target_extra: str = "",
    profile_extra: str = "",
    sections: str = "",
    schema: str = "schema_version = 4\n\n",
) -> str:
    return _BASE.format(
        target_extra=target_extra, profile_extra=profile_extra, sections=sections, schema=schema
    )


def _load_global(tmp_path, text: str) -> DaemonConfig:
    path = tmp_path / "config.toml"
    path.write_text(text, encoding="utf-8")
    return load_config(path)


def _load_project(tmp_path, base: DaemonConfig, text: str) -> DaemonConfig:
    root = tmp_path / "project"
    (root / ".refract").mkdir(parents=True, exist_ok=True)
    (root / ".refract" / "config.toml").write_text(text, encoding="utf-8")
    return load_project_config(root, base)


# Split literals keep removed names out of repository-wide greps.
_LF = "lang" "fuse"
_HIST = "history" "_turns"
_HIST_BYTES = "history" "_bytes"
_POLICIES = "retry" "Policies"
_POLICY = "retry" "Policy"
_ENV_SETS = "envs" "_vars"
_WINDOW = "context" "Window"

# (removed key, expected sanitized error, layer, global text or project overlay text)
_REMOVED = [
    (f"[{_LF}]", "Unsupported config sections", "global", _global(sections=f"[{_LF}]\nenabled = true\n")),
    (f"[daemon].{_HIST}", "Unsupported daemon settings", "global", _global().replace(
        'default_profile = "balanced"', f'default_profile = "balanced"\n{_HIST} = 8')),
    (f"[daemon].{_HIST_BYTES}", "Unsupported daemon settings", "global", _global().replace(
        'default_profile = "balanced"', f'default_profile = "balanced"\n{_HIST_BYTES} = 8')),
    (f"[{_POLICIES}]", "Unsupported config sections", "global",
     _global(sections=f"[{_POLICIES}.fast]\nretry_attempt = 1\n")),
    ("[envs]", "Unsupported config sections", "global", _global(sections="[envs.shared]\nA = \"1\"\n")),
    ("[telemetry]", "Unsupported config sections", "global", _global(sections="[telemetry]\nenabled = true\n")),
    (f"targets[].{_POLICY}", "Unsupported target settings", "global",
     _global(target_extra=f'{_POLICY} = "fast"')),
    (f"targets[].{_ENV_SETS}", "Unsupported target settings", "global",
     _global(target_extra=f'{_ENV_SETS} = ["shared"]')),
    ("targets[].envs", "Unsupported target settings", "global", _global(target_extra='envs = { A = "1" }')),
    (f"targets[].{_WINDOW}", "Unsupported target settings", "global",
     _global(target_extra=f"{_WINDOW} = 1000")),
    ("targets[].profile", "Unsupported target settings", "global",
     _global(target_extra='profile = "work"')),
    ("${NAME} in targets[].env", "Environment values cannot contain '${'; write the literal value", "global",
     _global(target_extra='env = { A = "${HOME}" }')),
    ("[logging].format", "Unsupported logging settings", "global", _global(sections='[logging]\nformat = "json"\n')),
    ("[logging].console", "Unsupported logging settings", "global", _global(sections="[logging]\nconsole = true\n")),
    ("[logging].capture_warnings", "Unsupported logging settings", "global",
     _global(sections="[logging]\ncapture_warnings = true\n")),
    ("[project]", "Unsupported project config sections", "project", '[project]\ndefault_profile = "balanced"\n'),
    ("[envs]", "Unsupported project config sections", "project", '[envs.shared]\nA = "1"\n'),
    (f"targets[].{_ENV_SETS}", "Unsupported project target settings", "project",
     f'[[targets]]\nid = "primary"\n{_ENV_SETS} = ["shared"]\n'),
    ("targets[].envs", "Unsupported project target settings", "project",
     '[[targets]]\nid = "primary"\nenvs = { A = "1" }\n'),
    ("${NAME} in targets[].env", "Environment values cannot contain '${'; write the literal value", "project",
     '[[targets]]\nid = "primary"\nenv = { A = "${HOME}" }\n'),
]


@pytest.mark.parametrize(
    ("key", "expected", "layer", "text"),
    _REMOVED,
    ids=[f"{layer}:{key}" for key, _, layer, _ in _REMOVED],
)
def test_removed_key_fails_load_with_generic_error(tmp_path, key, expected, layer, text) -> None:
    base = _load_global(tmp_path, _global()) if layer != "global" else None
    with pytest.raises(ValueError) as caught:
        if layer == "global":
            _load_global(tmp_path, text)
        else:
            _load_project(tmp_path, base, text)
    assert re.search(re.escape(expected) + r"$", str(caught.value)), str(caught.value)


def test_target_config_has_exact_v3_fields() -> None:
    assert [field.name for field in dataclasses.fields(TargetConfig)] == [
        "id", "backend", "model", "backend_profile", "reasoning", "system_prompt",
        "args", "max_concurrency", "retry", "env",
    ]
    assert [field.name for field in dataclasses.fields(RetryPolicy)] == [
        "attempts", "codes", "patterns",
    ]
    assert [field.name for field in dataclasses.fields(LoggingConfig)] == [
        "level", "file", "max_bytes", "backup_count",
    ]
    names = {field.name for field in dataclasses.fields(DaemonConfig)}
    assert not names & {"retry_policies", "envs", "project_profile_declarations"}


def test_inline_retry_and_literal_env_load(tmp_path) -> None:
    catalog = _load_global(tmp_path, _global(target_extra="""retry = { attempts = 2, codes = ["service_error"], patterns = ["overloaded"] }
env = { API_URL = "https://example.invalid", MODE = "$literal" }"""))

    target = catalog.targets[0]
    assert target.retry == RetryPolicy(attempts=2, codes=("service_error",), patterns=("overloaded",))
    assert target.env == {"API_URL": "https://example.invalid", "MODE": "$literal"}
    assert resolve_target_environment(catalog, target) == target.env


def test_retry_defaults_to_no_retry(tmp_path) -> None:
    target = _load_global(tmp_path, _global()).targets[0]
    assert target.retry == RetryPolicy(attempts=0, codes=(), patterns=())
    assert target.env == {}


def test_empty_inline_retry_table_means_no_retry(tmp_path) -> None:
    target = _load_global(tmp_path, _global(target_extra="retry = {}")).targets[0]
    assert target.retry == RetryPolicy(attempts=0, codes=(), patterns=())


@pytest.mark.parametrize("codes", ["[123]", '[""]', '["no_agent_messages"]'])
def test_non_code_retry_entries_are_unknown_codes(tmp_path, codes) -> None:
    with pytest.raises(ValueError, match=r"Unknown retry code"):
        _load_global(tmp_path, _global(target_extra=f"retry = {{ codes = {codes} }}"))


@pytest.mark.parametrize(
    "retry",
    [
        "{ attempts = -1 }",
        "{ attempts = true }",
        "{ attempts = false }",
        "{ attempts = 1.5 }",
        '{ attempts = "2" }',
        '{ codes = "service_error" }',
        '{ patterns = "temporarily unavailable" }',
        "{ patterns = [1] }",
        "{ patterns = [false] }",
        '{ patterns = [""] }',
        "{ unknown = 1 }",
        "2",
    ],
)
def test_malformed_inline_retry_is_rejected(tmp_path, retry) -> None:
    text = _global(target_extra=f"retry = {retry}")
    with pytest.raises(ValueError, match=r"Target has invalid retry settings"):
        _load_global(tmp_path, text)


def test_unknown_target_setting_is_rejected(tmp_path) -> None:
    text = _global(target_extra='capabilities = ["code"]')
    with pytest.raises(ValueError, match=r"Unsupported target settings"):
        _load_global(tmp_path, text)


def test_project_overlay_adds_profile_and_merges_existing_target_env(tmp_path) -> None:
    base = _load_global(tmp_path, _global(target_extra='env = { A = "global", B = "global" }'))
    resolved = _load_project(tmp_path, base, """[profiles.fast]
extends = "balanced"
code-review = "primary"

[[targets]]
id = "primary"
env = { B = "project", C = "project" }
""")

    assert resolve_execution_plan("worker-implement", resolved, "fast").selection.targets == ("primary",)
    assert resolved.targets[0].env == {"A": "global", "B": "project", "C": "project"}
    assert base.targets[0].env == {"A": "global", "B": "global"}


def test_project_overlay_cannot_add_targets(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError, match=r"Project config cannot add targets"):
        _load_project(tmp_path, base, '[[targets]]\nid = "local"\nenv = { A = "1" }\n')


def test_project_overlay_target_accepts_only_env(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError, match=r"Unsupported project target settings"):
        _load_project(tmp_path, base, '[[targets]]\nid = "primary"\nargs = ["--yolo"]\n')


def test_project_overlay_rejects_other_sections(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError, match=r"Unsupported project config sections"):
        _load_project(tmp_path, base, "[daemon]\nmax_jobs = 9\n")


def test_project_overlay_rejects_global_telemetry(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError, match=r"Unsupported project config sections"):
        _load_project(tmp_path, base, "[telemetry]\nenabled = true\n")


def test_global_config_rejects_pricing_section(tmp_path) -> None:
    with pytest.raises(ValueError, match=r"Unsupported config sections"):
        _load_global(
            tmp_path,
            _global() + '\n[pricing]\ncurrency = "EUR"\n[pricing.models.m]\ninput = "bad"\n',
        )


def test_project_overlay_rejects_global_pricing(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError, match=r"Unsupported project config sections"):
        _load_project(tmp_path, base, "[pricing]\ncurrency = 'USD'\n")


def test_example_v4_config_loads_and_covers_every_key(tmp_path, monkeypatch) -> None:
    import tomllib
    from pathlib import Path

    from refract.config.models import SelectionFile, TargetFile

    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    path = Path(__file__).resolve().parents[1] / "config.v4.toml"
    config = load_config(path)
    raw = tomllib.loads(path.read_text(encoding="utf-8"))

    assert {target.backend for target in config.targets} == {"agy", "codex", "pi", "claude"}
    assert set().union(*(set(item) for item in raw["targets"])) == set(TargetFile.model_fields)
    assert set(raw["daemon"]) == {
        "host", "port", "max_jobs", "default_profile", "breaker_failure_threshold",
        "breaker_base_cooldown_s", "breaker_max_cooldown_s", "ask_timeout_s", "mcp_auth",
        "quota_threshold_percent",
    }
    assert config.quota_threshold_percent == 95
    assert set(raw["logging"]) == {"level", "file", "max_bytes", "backup_count"}
    assert set(raw["notifications"]) == {"enabled"}
    assert "telegram" in raw
    assert set(raw["telegram"]) == {"user_id", "public_url", "port", "host"}
    assert config.telegram is not None
    assert config.telegram.user_id == 123456789
    assert config.telegram.public_url == "https://example.com"
    assert config.telegram.port == 8766
    assert config.telegram.host == "127.0.0.1"
    assert "telemetry" not in raw
    assert not hasattr(config, "telemetry")
    assert not hasattr(config, "ignored_keys")
    assert "pricing" not in raw
    assert not hasattr(config, "pricing")
    profiles = raw["profiles"].values()
    assert any("extends" in profile for profile in profiles)
    workflow_values = [
        value for profile in profiles for key, value in profile.items() if key != "extends"
    ]
    assert any(isinstance(value, str) for value in workflow_values)
    assert any(isinstance(value, list) for value in workflow_values)
    assert any(isinstance(value, dict) and "timeout_s" in value for value in workflow_values)
    assert any(isinstance(value, dict) and "reasoning" in value for value in workflow_values)
    assert any(isinstance(value, dict) and "strategy" in value for value in workflow_values)
    assert set().union(
        *(set(value) for value in workflow_values if isinstance(value, dict))
    ) == set(SelectionFile.model_fields)
    assert config.profile_issues == {}
    assert config.profiles["openai"]["worker-implement"].strategy == "round-robin"
    assert any(
        selection.reasoning
        for mapping in config.profiles.values()
        for selection in mapping.values()
    )
    # REFRACT_DISABLE is a non-secret switch; every other env value stays a placeholder.
    env_values = [value for target in config.targets for key, value in target.env.items() if key != "REFRACT_DISABLE"]
    assert env_values
    assert all("example" in value or "replace-me" in value for value in env_values)


def test_load_project_config_without_file_returns_base(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    assert load_project_config(tmp_path / "noproject", base) is base


def test_load_config_rejects_env_expansion_with_direct_message(tmp_path) -> None:
    text = _global(target_extra='env = { TOKEN = "${HOME}" }')
    with pytest.raises(ValueError, match=r"\$\{"):
        _load_global(tmp_path, text)


# Pydantic loader contract: schema_version, unknown keys, and error code and loc.

def _issues(caught) -> list[tuple[str, tuple[str | int, ...]]]:
    return [(issue.code, issue.loc) for issue in caught.value.issues]


def test_schema_version_loads(tmp_path) -> None:
    assert _load_global(tmp_path, _global()).default_profile == "balanced"


def test_missing_schema_version_reports_code_loc_and_fix(tmp_path) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(schema=""))
    assert _issues(caught) == [("missing", ("schema_version",))]
    assert "schema_version = 4" in caught.value.issues[0].hint


def test_wrong_schema_version_reports_literal_error(tmp_path) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(schema="schema_version = 2\n\n"))
    assert _issues(caught) == [("literal_error", ("schema_version",))]


def test_unknown_top_level_key_reports_extra_forbidden_at_key(tmp_path) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections='[unknown_section]\nfoo = "bar"\n'))
    assert _issues(caught) == [("extra_forbidden", ("unknown_section",))]


def test_unknown_retry_code_reports_exact_loc(tmp_path) -> None:
    text = _global(target_extra='retry = { attempts = 1, codes = ["service_error", "nope"] }')
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, text)
    assert _issues(caught) == [("literal_error", ("targets", 0, "retry", "codes", 1))]


def test_every_documented_retry_code_loads(tmp_path) -> None:
    codes = [
        "timeout", "service_error", "execution_error", "stdin_failed", "no_output",
        "context_overflow", "bad_cwd", "invalid_prompt", "invalid_args",
        "unsupported_option", "invalid_model", "missing_cli", "spawn_failed", "auth",
    ]
    text = _global(target_extra=f"retry = {{ attempts = 1, codes = {codes!r} }}".replace("'", '"'))
    assert _load_global(tmp_path, text).targets[0].retry.codes == tuple(codes)


def test_project_overlay_error_carries_code_and_loc(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError) as caught:
        _load_project(tmp_path, base, "[project]\nx = 1\n")
    assert _issues(caught) == [("extra_forbidden", ("project",))]


def test_toml_syntax_error_carries_code_and_empty_loc(tmp_path) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, "schema_version = \n")
    assert _issues(caught) == [("toml_syntax", ())]


@pytest.mark.parametrize("sentinel", ["false", "", "none", "None", "OFF", "-", "  "])
def test_logging_file_sentinels_disable_file_logging(tmp_path, sentinel) -> None:
    config = _load_global(tmp_path, _global(sections=f'[logging]\nfile = "{sentinel}"'))
    assert config.logging.file is None


def test_logging_level_is_trimmed_and_uppercased(tmp_path) -> None:
    config = _load_global(tmp_path, _global(sections='[logging]\nlevel = " debug "'))
    assert config.logging.level == "DEBUG"


@pytest.mark.parametrize("setting", ['max_bytes = "5"', "max_bytes = 1.9", "backup_count = 2.7", "max_bytes = true"])
def test_logging_retention_rejects_coerced_values(tmp_path, setting) -> None:
    with pytest.raises(ValueError):
        _load_global(tmp_path, _global(sections=f"[logging]\n{setting}"))


# Schema version type strictness, both loaders.

@pytest.mark.parametrize("value", ["true", "4.0", '"4"', "2"])
def test_global_schema_version_requires_integer_four(tmp_path, value) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(schema=f"schema_version = {value}\n\n"))
    assert _issues(caught) == [("literal_error", ("schema_version",))]
    assert "schema_version = 4" in caught.value.issues[0].hint


@pytest.mark.parametrize("value", ["true", "4.0", '"4"', "2"])
def test_project_schema_version_requires_integer_four(tmp_path, value) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError) as caught:
        _load_project(tmp_path, base, f"schema_version = {value}\n")
    assert _issues(caught) == [("literal_error", ("schema_version",))]
    assert "schema_version = 4" in caught.value.issues[0].hint


def test_project_schema_version_four_loads(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    assert _load_project(tmp_path, base, "schema_version = 4\n") == base


# Target identity and type validation through the public loader.

_TARGET = 'id = "primary"\nbackend = "codex"'


def _with_target(tmp_path, target_body: str, extra: str = ""):
    text = _global().replace(_TARGET, target_body) + extra
    return _load_global(tmp_path, text)


def test_duplicate_target_ids_are_rejected(tmp_path) -> None:
    extra = '\n[[targets]]\nid = "primary"\nbackend = "pi"\n'
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=extra))
    assert _issues(caught) == [("duplicate_target", ("targets", 1))]
    assert caught.value.payload()["code"] == "config_invalid"


@pytest.mark.parametrize(
    ("body", "code", "loc"),
    [
        ('backend = "codex"', "missing", ("targets", 0, "id")),
        ('id = ""\nbackend = "codex"', "empty_string", ("targets", 0, "id")),
        ('id = "  "\nbackend = "codex"', "empty_string", ("targets", 0, "id")),
        ('id = "primary"', "missing", ("targets", 0, "backend")),
        ('id = "primary"\nbackend = "nope"', "literal_error", ("targets", 0, "backend")),
        ('id = "primary"\nbackend = 3', "literal_error", ("targets", 0, "backend")),
        (f'{_TARGET}\nargs = "--x"', "list_type", ("targets", 0, "args")),
        (f"{_TARGET}\nargs = 5", "list_type", ("targets", 0, "args")),
        (f"{_TARGET}\nargs = [1]", "string_type", ("targets", 0, "args", 0)),
        (f'{_TARGET}\nargs = ["a", false]', "string_type", ("targets", 0, "args", 1)),
        (f"{_TARGET}\nmodel = 1", "string_type", ("targets", 0, "model")),
        (f"{_TARGET}\nreasoning = true", "string_type", ("targets", 0, "reasoning")),
        (f"{_TARGET}\nsystem_prompt = 2", "string_type", ("targets", 0, "system_prompt")),
        (f"{_TARGET}\nbackend_profile = 1.5", "string_type", ("targets", 0, "backend_profile")),
    ],
)
def test_target_identity_and_type_errors_carry_code_and_loc(tmp_path, body, code, loc) -> None:
    with pytest.raises(ValueError) as caught:
        _with_target(tmp_path, body)
    assert _issues(caught) == [(code, loc)]
    assert caught.value.payload()["code"] == "config_invalid"


# Logging validation through the public loader.

def _logging(tmp_path, body: str):
    return _load_global(tmp_path, _global(sections=f"[logging]\n{body}"))


def test_logging_file_false_disables_log_file(tmp_path) -> None:
    assert _logging(tmp_path, "file = false").logging.file is None


@pytest.mark.parametrize("value", ["true", "5", "['a']"])
def test_logging_file_rejects_non_string_paths(tmp_path, value) -> None:
    with pytest.raises(ValueError) as caught:
        _logging(tmp_path, f"file = {value}")
    assert _issues(caught) == [("log_file_type", ("logging", "file"))]


def test_logging_file_defaults_and_resolves_relative_to_home(tmp_path) -> None:
    config = _logging(tmp_path, 'file = "logs/app.log"')
    assert config.logging.file == config.home / "logs" / "app.log"
    assert _load_global(tmp_path, _global()).logging.file is not None


def test_logging_file_keeps_absolute_path(tmp_path) -> None:
    target = tmp_path / "abs" / "app.log"
    assert _logging(tmp_path, f"file = '{target}'").logging.file == target


@pytest.mark.parametrize("level", ['"LOUD"', '""', "5", "true"])
def test_logging_level_rejects_invalid_and_non_string(tmp_path, level) -> None:
    with pytest.raises(ValueError) as caught:
        _logging(tmp_path, f"level = {level}")
    assert [loc for _, loc in _issues(caught)] == [("logging", "level")]


@pytest.mark.parametrize(
    ("setting", "loc"),
    [("max_bytes = 0", ("logging", "max_bytes")), ("backup_count = -1", ("logging", "backup_count"))],
)
def test_logging_retention_rejects_out_of_range(tmp_path, setting, loc) -> None:
    with pytest.raises(ValueError) as caught:
        _logging(tmp_path, setting)
    assert _issues(caught) == [("greater_than_equal", loc)]


def test_logging_backup_count_zero_is_accepted(tmp_path) -> None:
    assert _logging(tmp_path, "backup_count = 0").logging.backup_count == 0


# Project overlay edge cases.

def test_empty_project_file_preserves_base(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    assert _load_project(tmp_path, base, "") == base


def test_project_empty_targets_preserves_base(tmp_path) -> None:
    base = _load_global(tmp_path, _global())
    assert _load_project(tmp_path, base, "targets = []\n") == base


@pytest.mark.parametrize(
    ("text", "code", "loc"),
    [
        ('targets = "primary"\n', "list_type", ("targets",)),
        ("targets = 5\n", "list_type", ("targets",)),
        ("targets = [1]\n", "model_type", ("targets", 0)),
        ('[targets]\nid = "primary"\n', "list_type", ("targets",)),
    ],
)
def test_malformed_project_target_container_is_rejected(tmp_path, text, code, loc) -> None:
    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError) as caught:
        _load_project(tmp_path, base, text)
    assert _issues(caught) == [(code, loc)]


def test_schema_version_4_loads_with_dynamic_agent_keys(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
code-review = ["primary"]
custom-agent = { targets = ["primary"], timeout_s = 30 }
""",
    )
    assert catalog.profiles["balanced"] == {
        "worker-implement": TargetSelection(("primary",), 0),
        "code-review": TargetSelection(("primary",), 0),
        "custom-agent": TargetSelection(("primary",), 30),
    }


@pytest.mark.parametrize("version", ["1", "3", "5", '"4"', "true"])
def test_non_v4_schema_version_fails_with_rename_hint(tmp_path, version: str) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(
            tmp_path,
            f"""schema_version = {version}

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
""",
        )
    assert caught.value.payload()["code"] == "config_invalid"
    issue = caught.value.issues[0]
    assert issue.loc == ("schema_version",)
    for token in (
        "schema_version = 4",
        "implement",
        "worker-implement",
        "review",
        "code-review",
        "consult",
        "adviser",
        "other",
        "general",
    ):
        assert token in issue.hint


@pytest.mark.parametrize(
    "bad_key",
    ["BadAgent", "_leading", "has_underscore", '""', "a" * 65],
    ids=["uppercase", "leading-underscore", "underscore", "empty", "too-long"],
)
def test_invalid_agent_key_in_profile_is_an_entry_issue_at_loc(tmp_path, bad_key: str) -> None:
    key_toml = bad_key if bad_key.startswith('"') else f'"{bad_key}"'
    expected_key = "" if bad_key == '""' else bad_key
    catalog = _load_global(
        tmp_path,
        f"""schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
{key_toml} = "primary"
""",
    )
    issue = catalog.profile_issues[("balanced", expected_key)]
    assert issue.code == "invalid_agent_name"
    assert issue.loc == ("profiles", "balanced", expected_key)


def test_extends_inherits_and_overrides_dynamic_agent_keys(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "child"

[[targets]]
id = "primary"
backend = "codex"

[[targets]]
id = "secondary"
backend = "codex"

[profiles.base]
worker-implement = "primary"
adviser = "primary"

[profiles.child]
extends = "base"
adviser = "secondary"
my-custom-agent = "secondary"
""",
    )
    assert catalog.profiles["child"] == {
        "worker-implement": TargetSelection(("primary",), 0),
        "adviser": TargetSelection(("secondary",), 0),
        "my-custom-agent": TargetSelection(("secondary",), 0),
    }


def test_guidance_and_removed_example_absent() -> None:
    from pathlib import Path

    import refract.config as config_pkg
    import refract.config.load as config_load

    removed_fn = "load_" + "guidance"
    removed_example = "task_" + "guide.json.example"
    assert not hasattr(config_pkg, removed_fn)
    assert not hasattr(config_load, removed_fn)
    assert not (Path(__file__).resolve().parents[1] / removed_example).exists()
    assert not (Path(__file__).resolve().parents[1] / "config.v3.toml").exists()


@pytest.mark.parametrize("legacy_key", ["implement", "review", "consult", "other"])
def test_legacy_workflow_keys_in_v4_profile_are_entry_issues_with_rename_hint(tmp_path, legacy_key: str) -> None:
    catalog = _load_global(
        tmp_path,
        f"""schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
{legacy_key} = "primary"
""",
    )
    issue = catalog.profile_issues[("balanced", legacy_key)]
    assert issue.code == "invalid_agent_name"
    assert issue.loc == ("profiles", "balanced", legacy_key)
    for token in (
        "implement -> worker-implement",
        "review -> code-review",
        "consult -> adviser",
        "other -> general",
    ):
        assert token in issue.hint


def test_target_env_rejects_refract_token_in_global_and_project_config(tmp_path) -> None:
    with pytest.raises(ValueError) as global_caught:
        _load_global(tmp_path, _global(target_extra='env = { REFRACT_TOKEN = "secret" }'))
    assert _issues(global_caught) == [("env_key_reserved", ("targets", 0, "env"))]

    base = _load_global(tmp_path, _global())
    with pytest.raises(ValueError) as project_caught:
        _load_project(tmp_path, base, '[[targets]]\nid = "primary"\nenv = { REFRACT_TOKEN = "secret" }\n')
    assert _issues(project_caught) == [("env_key_reserved", ("targets", 0, "env"))]

    loaded = _load_global(
        tmp_path,
        _global(target_extra='env = { REFRACT_TOKEN_OTHER = "ok", MY_REFRACT_TOKEN = "ok" }'),
    )
    assert loaded.targets[0].env == {"REFRACT_TOKEN_OTHER": "ok", "MY_REFRACT_TOKEN": "ok"}


def test_profile_entry_reasoning_loads_and_defaults_to_empty(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
code-review = ["primary"]
adviser = { targets = ["primary"], reasoning = "high" }
general = { targets = ["primary"], timeout_s = 60, reasoning = "" }
""",
    )
    assert catalog.profile_issues == {}
    adviser = catalog.profiles["balanced"]["adviser"]
    assert adviser.targets == ("primary",)
    assert adviser.timeout_s == 0
    assert adviser.reasoning == "high"
    assert catalog.profiles["balanced"]["worker-implement"].reasoning == ""
    assert catalog.profiles["balanced"]["code-review"].reasoning == ""
    assert catalog.profiles["balanced"]["general"].reasoning == ""


@pytest.mark.parametrize(
    "value",
    ["off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"],
    ids=["off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"],
)
def test_profile_entry_accepts_every_backend_reasoning_value(tmp_path, value: str) -> None:
    catalog = _load_global(
        tmp_path,
        _global(profile_extra=f'general = {{ targets = ["primary"], reasoning = "{value}" }}'),
    )
    assert catalog.profile_issues == {}
    assert catalog.profiles["balanced"]["general"].reasoning == value


def test_extends_inherits_entry_reasoning_unless_child_maps_agent_again(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "child"

[[targets]]
id = "primary"
backend = "codex"

[[targets]]
id = "secondary"
backend = "codex"

[profiles.base]
worker-implement = { targets = ["primary"], timeout_s = 30, reasoning = "high" }
code-review = { targets = ["primary"], reasoning = "medium" }
adviser = { targets = ["primary"], reasoning = "xhigh" }

[profiles.child]
extends = "base"
code-review = "secondary"
adviser = { targets = ["secondary"], reasoning = "low" }
""",
    )
    assert catalog.profile_issues == {}
    inherited = catalog.profiles["child"]["worker-implement"]
    assert inherited.targets == ("primary",)
    assert inherited.timeout_s == 30
    assert inherited.reasoning == "high"
    remapped = catalog.profiles["child"]["code-review"]
    assert remapped.targets == ("secondary",)
    assert remapped.reasoning == ""
    overridden = catalog.profiles["child"]["adviser"]
    assert overridden.targets == ("secondary",)
    assert overridden.reasoning == "low"

    project = _load_project(
        tmp_path,
        catalog,
        '[profiles.local]\nextends = "base"\ncode-review = ["secondary"]\n',
    )
    assert project.profile_issues == {}
    assert project.profiles["local"]["worker-implement"].reasoning == "high"
    assert project.profiles["local"]["code-review"].reasoning == ""


def test_profile_entry_strategy_loads_and_defaults_to_quota_first(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
code-review = ["primary"]
adviser = { targets = ["primary"], strategy = "round-robin" }
general = { targets = "primary", timeout_s = 60, strategy = "quota-first" }
custom-agent = { targets = ["primary"], timeout_s = 30 }
""",
    )
    assert catalog.profile_issues == {}
    assert catalog.profiles["balanced"]["worker-implement"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["code-review"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["adviser"].strategy == "round-robin"
    assert catalog.profiles["balanced"]["general"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["custom-agent"].strategy == "quota-first"


def test_extends_inherits_entry_strategy_unless_child_maps_agent_again(tmp_path) -> None:
    catalog = _load_global(
        tmp_path,
        """schema_version = 4

[daemon]
default_profile = "child"

[[targets]]
id = "primary"
backend = "codex"

[[targets]]
id = "secondary"
backend = "codex"

[profiles.base]
worker-implement = { targets = ["primary"], timeout_s = 30, strategy = "round-robin" }
code-review = { targets = ["primary"], strategy = "round-robin" }
adviser = { targets = ["primary"], strategy = "round-robin" }

[profiles.child]
extends = "base"
code-review = "secondary"
adviser = { targets = ["secondary"], strategy = "quota-first" }
""",
    )
    assert catalog.profile_issues == {}
    inherited = catalog.profiles["child"]["worker-implement"]
    assert inherited.targets == ("primary",)
    assert inherited.timeout_s == 30
    assert inherited.strategy == "round-robin"
    remapped = catalog.profiles["child"]["code-review"]
    assert remapped.targets == ("secondary",)
    assert remapped.strategy == "quota-first"
    overridden = catalog.profiles["child"]["adviser"]
    assert overridden.targets == ("secondary",)
    assert overridden.strategy == "quota-first"

    project = _load_project(
        tmp_path,
        catalog,
        '[profiles.local]\nextends = "base"\ncode-review = ["secondary"]\n',
    )
    assert project.profile_issues == {}
    assert project.profiles["local"]["worker-implement"].strategy == "round-robin"
    assert project.profiles["local"]["code-review"].strategy == "quota-first"


def test_daemon_quota_threshold_percent_defaults_and_accepts_bounds(tmp_path) -> None:
    assert _load_global(tmp_path, _global()).quota_threshold_percent == 95
    low = _load_global(
        tmp_path,
        _global().replace('default_profile = "balanced"', 'default_profile = "balanced"\nquota_threshold_percent = 1'),
    )
    assert low.quota_threshold_percent == 1
    high = _load_global(
        tmp_path,
        _global().replace('default_profile = "balanced"', 'default_profile = "balanced"\nquota_threshold_percent = 100'),
    )
    assert high.quota_threshold_percent == 100


@pytest.mark.parametrize(
    ("raw_value", "code"),
    [
        ("0", "greater_than_equal"),
        ("-1", "greater_than_equal"),
        ("101", "less_than_equal"),
        ("true", "int_type"),
        ('"95"', "int_type"),
        ("95.5", "int_type"),
    ],
    ids=["zero", "negative", "above-100", "bool", "string", "float"],
)
def test_daemon_quota_threshold_percent_rejects_out_of_range_and_non_int(
    tmp_path, raw_value: str, code: str
) -> None:
    text = _global().replace(
        'default_profile = "balanced"',
        f'default_profile = "balanced"\nquota_threshold_percent = {raw_value}',
    )
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, text)
    assert _issues(caught) == [(code, ("daemon", "quota_threshold_percent"))]
    assert "quota_threshold_percent" in str(caught.value)
    assert "port" not in str(caught.value)


def test_backend_reasoning_values_match_design_table() -> None:
    from refract.config.reasoning import ALL_REASONING_VALUES, BACKEND_REASONING_VALUES

    assert dict(BACKEND_REASONING_VALUES) == {
        "claude": ("low", "medium", "high", "xhigh", "max"),
        "codex": (
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ),
        "pi": ("off", "minimal", "low", "medium", "high", "xhigh", "max"),
        "agy": ("low", "medium", "high", "xhigh"),
    }
    assert ALL_REASONING_VALUES == frozenset(
        {"off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"}
    )


def test_example_v4_config_has_base_name_agy_target_with_reasoning(tmp_path, monkeypatch) -> None:
    from pathlib import Path

    from refract.config.reasoning import BACKEND_REASONING_VALUES
    from refract.runner.agy_catalog import split_model_level

    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    path = Path(__file__).resolve().parents[1] / "config.v4.toml"
    config = load_config(path)

    matches = [
        target
        for target in config.targets
        if target.backend == "agy"
        and target.model
        and split_model_level(target.model)[1] == ""
        and target.reasoning in BACKEND_REASONING_VALUES["agy"]
    ]
    assert len(matches) == 1
    assert matches[0].args == ("--print-timeout", "60m")
    assert matches[0].env == {"REFRACT_DISABLE": "1"}


# Telegram configuration table.


def _telegram_section(
    *,
    user_id: str | None = "123456789",
    public_url: str | None = '"https://example.com"',
    port: str | None = None,
    host: str | None = None,
    extra: str = "",
) -> str:
    lines = ["[telegram]"]
    if user_id is not None:
        lines.append(f"user_id = {user_id}")
    if public_url is not None:
        lines.append(f"public_url = {public_url}")
    if port is not None:
        lines.append(f"port = {port}")
    if host is not None:
        lines.append(f"host = {host}")
    if extra:
        lines.append(extra)
    return "\n".join(lines) + "\n"


def test_config_without_telegram_table_sets_telegram_to_none(tmp_path) -> None:
    config = _load_global(tmp_path, _global())
    assert hasattr(config, "telegram")
    assert config.telegram is None


def test_telegram_table_loads_fields_and_exports_frozen_config(tmp_path) -> None:
    import refract.config as config_pkg

    config = _load_global(
        tmp_path,
        _global(
            sections=_telegram_section(
                user_id="42",
                public_url='"https://mini.example.com/"',
                port="9001",
                host='"0.0.0.0"',
            )
        ),
    )

    assert hasattr(config_pkg, "TelegramConfig")
    assert "TelegramConfig" in config_pkg.__all__
    telegram_cls = config_pkg.TelegramConfig
    assert dataclasses.is_dataclass(telegram_cls)
    assert config.telegram == telegram_cls(
        user_id=42,
        public_url="https://mini.example.com",
        port=9001,
        host="0.0.0.0",
    )
    assert config.telegram is not None
    with pytest.raises(dataclasses.FrozenInstanceError):
        config.telegram.port = 9999


@pytest.mark.parametrize(
    ("port_toml", "expected_port"),
    [(None, 8766), ("1", 1), ("8766", 8766), ("65535", 65535)],
    ids=["default", "min", "default-explicit", "max"],
)
def test_telegram_port_defaults_and_accepts_valid_range(
    tmp_path, port_toml: str | None, expected_port: int
) -> None:
    config = _load_global(tmp_path, _global(sections=_telegram_section(port=port_toml)))
    assert config.telegram is not None
    assert config.telegram.port == expected_port


@pytest.mark.parametrize(
    "public_url",
    [
        '"http://example.com"',
        '"example.com"',
        '""',
        '"   "',
        '"https://"',
        '"HTTPS://example.com"',
        '"https://example.com?query=1"',
        '"https://example.com?"',
        '"https://example.com/app?"',
        '"https://example.com#frag"',
        '"https://example.com#"',
        '"https://example.com/app#"',
        '"https://user:pass@example.com"',
        '"https://example.com/with space"',
        "123",
    ],
    ids=[
        "http-scheme",
        "no-scheme",
        "empty",
        "whitespace",
        "no-host",
        "uppercase-scheme",
        "query",
        "bare-query",
        "path-bare-query",
        "fragment",
        "bare-fragment",
        "path-bare-fragment",
        "userinfo",
        "embedded-space",
        "non-string",
    ],
)
def test_telegram_public_url_rejects_invalid_values(tmp_path, public_url: str) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=_telegram_section(public_url=public_url)))
    assert [loc for _, loc in _issues(caught)] == [("telegram", "public_url")]


@pytest.mark.parametrize(
    "user_id",
    ["0", "-1", "true", "false", '"123"', "1.5"],
    ids=["zero", "negative", "bool-true", "bool-false", "string", "float"],
)
def test_telegram_user_id_must_be_positive_integer(tmp_path, user_id: str) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=_telegram_section(user_id=user_id)))
    assert [loc for _, loc in _issues(caught)] == [("telegram", "user_id")]


@pytest.mark.parametrize(
    "port",
    ["0", "-1", "65536", "true", "false", '"8766"', "8766.5"],
    ids=["zero", "negative", "above-max", "bool-true", "bool-false", "string", "float"],
)
def test_telegram_port_rejects_invalid_values(tmp_path, port: str) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=_telegram_section(port=port)))
    assert [loc for _, loc in _issues(caught)] == [("telegram", "port")]


@pytest.mark.parametrize(
    ("host_toml", "expected_host"),
    [
        (None, "127.0.0.1"),
        ('"127.0.0.1"', "127.0.0.1"),
        ('"0.0.0.0"', "0.0.0.0"),
        ('"::"', "::"),
        ('"::1"', "::1"),
        ('"192.168.1.10"', "192.168.1.10"),
        ('"0:0::0"', "::"),
        ('"0:0:0:0:0:0:0:1"', "::1"),
    ],
    ids=[
        "default",
        "loopback",
        "any-ipv4",
        "any-ipv6",
        "loopback-ipv6",
        "private-ipv4",
        "ipv6-normalized",
        "ipv6-loopback-normalized",
    ],
)
def test_telegram_host_defaults_accepts_ip_literals_and_normalizes(
    tmp_path, host_toml: str | None, expected_host: str
) -> None:
    config = _load_global(tmp_path, _global(sections=_telegram_section(host=host_toml)))
    assert config.telegram is not None
    assert config.telegram.host == expected_host


@pytest.mark.parametrize(
    "host",
    ['"localhost"', '""', '" "', '"999.1.1.1"', '"0.0.0.0 "', "123", "true"],
    ids=["hostname", "empty", "whitespace", "bad-octet", "trailing-space", "integer", "boolean"],
)
def test_telegram_host_rejects_invalid_values(tmp_path, host: str) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=_telegram_section(host=host)))
    issues = _issues(caught)
    assert [loc for _, loc in issues] == [("telegram", "host")]
    if host.startswith('"'):
        assert [code for code, _ in issues] == ["telegram_host"]


@pytest.mark.parametrize(
    ("kwargs", "missing_key"),
    [
        ({"user_id": None}, "user_id"),
        ({"public_url": None}, "public_url"),
    ],
    ids=["missing-user-id", "missing-public-url"],
)
def test_telegram_requires_user_id_and_public_url(
    tmp_path, kwargs: dict[str, str | None], missing_key: str
) -> None:
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, _global(sections=_telegram_section(**kwargs)))
    assert _issues(caught) == [("missing", ("telegram", missing_key))]


def test_telegram_rejects_unknown_keys_such_as_token(tmp_path) -> None:
    secret = "123456:TEST-TOKEN"
    with pytest.raises(ValueError) as caught:
        _load_global(
            tmp_path,
            _global(sections=_telegram_section(extra=f'token = "{secret}"')),
        )
    assert _issues(caught) == [("extra_forbidden", ("telegram", "token"))]
    assert secret not in str(caught.value)


def test_project_overlay_rejects_telegram_and_preserves_base_telegram(tmp_path) -> None:
    base = _load_global(tmp_path, _global(sections=_telegram_section(port="8770")))
    with pytest.raises(ValueError) as caught:
        _load_project(tmp_path, base, _telegram_section())
    assert _issues(caught) == [("extra_forbidden", ("telegram",))]

    merged = _load_project(
        tmp_path,
        base,
        '[profiles.local]\nextends = "balanced"\n',
    )
    assert merged.telegram == base.telegram


def test_config_edit_and_write_preserve_telegram_section(tmp_path) -> None:
    from refract.config.edit import ConfigDocument
    from refract.config.load import load_config_bytes
    from refract.config.write import validate_global

    raw = _global(sections=_telegram_section(user_id="777", port="8800")).encode("utf-8")
    document = ConfigDocument.parse(raw)
    document.set_target_value("primary", "model", "updated-model")
    updated = document.dumps()

    config_path = tmp_path / "config.toml"
    assert validate_global(updated, config_path, ()) == []
    loaded = load_config_bytes(updated, config_path)
    assert loaded.telegram is not None
    assert loaded.telegram.user_id == 777
    assert loaded.telegram.public_url == "https://example.com"
    assert loaded.telegram.port == 8800
