from __future__ import annotations

import dataclasses
import re
from pathlib import Path

import pytest

from refract.config import (
    ConfigurationLoadError,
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
impl = "primary"
review = "primary"
advise = "primary"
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


def test_remotes_list_and_target_remote_id(tmp_path):
    config = _load_global(tmp_path, _global(
        target_extra='remote_id = "homepc"',
        sections='[[remotes]]\nid = "homepc"\nssh_profile = "home-alias"\nbase_dir = "/srv/refract"\n'
                 'enable_quota_probe = true\n',
    ))
    remote = config.remote_host("homepc")
    assert (remote.id, remote.ssh_profile, remote.base_dir, remote.enable_quota_probe) == (
        "homepc", "home-alias", "/srv/refract", True
    )
    assert config.targets[0].remote_id == "homepc"


def test_remote_defaults(tmp_path):
    config = _load_global(tmp_path, _global(sections='[[remotes]]\nid = "homepc"\n'))
    remote = config.remote_host("homepc")
    assert (remote.ssh_profile, remote.base_dir, remote.enable_quota_probe) == ("homepc", "~/.refract/remote", False)
    assert config.targets[0].remote_id == ""


def test_undeclared_remote_is_unknown(tmp_path):
    config = _load_global(tmp_path, _global())
    assert config.remotes == {}
    with pytest.raises(ValueError, match="Unknown remote other"):
        config.remote_host("other")


@pytest.mark.parametrize(
    ("sections", "target_extra", "code", "loc"),
    [
        ('[[remotes]]\nid = "a"\n\n[[remotes]]\nid = "a"\n', "", "duplicate_remote", ("remotes", 1)),
        ("", 'remote_id = "nowhere"', "unknown_remote", ("targets", 0, "remote_id")),
        ('[[remotes]]\nid = "a"\npython = "python3"\n', "", "extra_forbidden", ("remotes", 0, "python")),
        ('[[remotes]]\nid = "a/b"\n', "", "remote_name", ("remotes", 0, "id")),
        ('[[remotes]]\nid = "a"\nssh_profile = "-oProxyCommand=x"\n', "", "remote_name", ("remotes", 0, "ssh_profile")),
        ('[remotes.example]\nbase_dir = "x"\n', "", "list_type", ("remotes",)),
    ],
)
def test_remote_config_issues(tmp_path, sections, target_extra, code, loc):
    with pytest.raises(ConfigurationLoadError) as caught:
        _load_global(tmp_path, _global(sections=sections, target_extra=target_extra))
    assert [(issue.code, issue.loc) for issue in caught.value.issues] == [(code, loc)]


def test_project_overlay_cannot_set_remote_id(tmp_path) -> None:
    base = _load_global(tmp_path, _global(sections='[[remotes]]\nid = "homepc"\n'))
    with pytest.raises(ValueError, match="Unsupported project target settings"):
        _load_project(tmp_path, base, '[[targets]]\nid = "primary"\nremote_id = "homepc"\n')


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
        "id", "backend", "model", "reasoning",
        "args", "max_concurrency", "retry", "env", "remote_id",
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
review = "primary"

[[targets]]
id = "primary"
env = { B = "project", C = "project" }
""")

    assert resolve_execution_plan("impl", resolved, "fast").selection.targets == ("primary",)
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
        "quota_threshold_percent", "quota_poll_interval_s", "default_strategy",
        "session_ask_timeout_s",
    }
    assert config.session_ask_timeout_s == 600
    assert raw["telegram"] == {"user_id": 123456789}
    assert config.telegram_user_id == 123456789
    assert config.quota_threshold_percent == 95
    assert config.quota_poll_interval_s == 300
    assert config.default_strategy == "quota-first"
    assert set(raw["logging"]) == {"level", "file", "max_bytes", "backup_count"}
    assert set(raw["notifications"]) == {"enabled"}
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
    assert config.profiles["openai"]["impl"].strategy == "round-robin"
    selection = config.profiles["openai"]["review"]
    assert selection.strategy == "weighted"
    assert selection.weights == (("codex/terra-high", 3),)
    assert any(
        selection.reasoning
        for mapping in config.profiles.values()
        for selection in mapping.values()
    )
    # REFRACT_DISABLE is a non-secret switch; every other env value stays a placeholder.
    env_values = [value for target in config.targets for key, value in target.env.items() if key != "REFRACT_DISABLE"]
    assert env_values
    assert all("example" in value or "replace-me" in value for value in env_values)


def test_session_ask_timeout_defaults_to_600_and_telegram_is_off(tmp_path) -> None:
    config = _load_global(tmp_path, _global())
    assert config.session_ask_timeout_s == 600
    assert config.telegram_user_id is None


def test_telegram_user_id_loads(tmp_path) -> None:
    config = _load_global(tmp_path, _global(sections="[telegram]\nuser_id = 42\n"))
    assert config.telegram_user_id == 42


@pytest.mark.parametrize("key", ["public_url", "port", "host"])
def test_telegram_rejects_keys_other_than_user_id(tmp_path, key) -> None:
    value = '"https://example.test"' if key != "port" else "8080"
    text = _global(sections=f"[telegram]\nuser_id = 42\n{key} = {value}\n")
    with pytest.raises(ConfigurationLoadError):
        _load_global(tmp_path, text)


@pytest.mark.parametrize("value", [30, 600, 3540])
def test_session_ask_timeout_accepts_the_range(tmp_path, value) -> None:
    text = _global().replace('default_profile = "balanced"', f'default_profile = "balanced"\nsession_ask_timeout_s = {value}')
    assert _load_global(tmp_path, text).session_ask_timeout_s == value


@pytest.mark.parametrize("value", [29, 3541])
def test_session_ask_timeout_rejects_values_outside_the_range(tmp_path, value) -> None:
    text = _global().replace('default_profile = "balanced"', f'default_profile = "balanced"\nsession_ask_timeout_s = {value}')
    with pytest.raises(ConfigurationLoadError):
        _load_global(tmp_path, text)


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
        (f'{_TARGET}\nsystem_prompt = "s"', "extra_forbidden", ("targets", 0, "system_prompt")),
        (f'{_TARGET}\nbackend_profile = "p"', "extra_forbidden", ("targets", 0, "backend_profile")),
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
impl = "primary"
review = ["primary"]
custom-agent = { targets = ["primary"], timeout_s = 30 }
""",
    )
    assert catalog.profiles["balanced"] == {
        "impl": TargetSelection(("primary",), 0),
        "review": TargetSelection(("primary",), 0),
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
impl = "primary"
""",
        )
    assert caught.value.payload()["code"] == "config_invalid"
    issue = caught.value.issues[0]
    assert issue.loc == ("schema_version",)
    assert "schema_version = 4" in issue.hint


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
impl = "primary"
advise = "primary"

[profiles.child]
extends = "base"
advise = "secondary"
my-custom-agent = "secondary"
""",
    )
    assert catalog.profiles["child"] == {
        "impl": TargetSelection(("primary",), 0),
        "advise": TargetSelection(("secondary",), 0),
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
impl = "primary"
review = ["primary"]
advise = { targets = ["primary"], reasoning = "high" }
general = { targets = ["primary"], timeout_s = 60, reasoning = "" }
""",
    )
    assert catalog.profile_issues == {}
    advise = catalog.profiles["balanced"]["advise"]
    assert advise.targets == ("primary",)
    assert advise.timeout_s == 0
    assert advise.reasoning == "high"
    assert catalog.profiles["balanced"]["impl"].reasoning == ""
    assert catalog.profiles["balanced"]["review"].reasoning == ""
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
impl = { targets = ["primary"], timeout_s = 30, reasoning = "high" }
review = { targets = ["primary"], reasoning = "medium" }
advise = { targets = ["primary"], reasoning = "xhigh" }

[profiles.child]
extends = "base"
review = "secondary"
advise = { targets = ["secondary"], reasoning = "low" }
""",
    )
    assert catalog.profile_issues == {}
    inherited = catalog.profiles["child"]["impl"]
    assert inherited.targets == ("primary",)
    assert inherited.timeout_s == 30
    assert inherited.reasoning == "high"
    remapped = catalog.profiles["child"]["review"]
    assert remapped.targets == ("secondary",)
    assert remapped.reasoning == ""
    overridden = catalog.profiles["child"]["advise"]
    assert overridden.targets == ("secondary",)
    assert overridden.reasoning == "low"

    project = _load_project(
        tmp_path,
        catalog,
        '[profiles.local]\nextends = "base"\nreview = ["secondary"]\n',
    )
    assert project.profile_issues == {}
    assert project.profiles["local"]["impl"].reasoning == "high"
    assert project.profiles["local"]["review"].reasoning == ""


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
impl = "primary"
review = ["primary"]
advise = { targets = ["primary"], strategy = "round-robin" }
general = { targets = "primary", timeout_s = 60, strategy = "quota-first" }
custom-agent = { targets = ["primary"], timeout_s = 30 }
""",
    )
    assert catalog.profile_issues == {}
    assert catalog.profiles["balanced"]["impl"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["review"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["advise"].strategy == "round-robin"
    assert catalog.profiles["balanced"]["general"].strategy == "quota-first"
    assert catalog.profiles["balanced"]["custom-agent"].strategy == "quota-first"


@pytest.mark.parametrize("strategy", ["quota-balanced", "weighted", "least-active"])
def test_new_profile_entry_strategy_loads(tmp_path, strategy: str) -> None:
    entry = f'general = {{ targets = ["primary"], strategy = "{strategy}" }}'
    catalog = _load_global(tmp_path, _global(profile_extra=entry))

    assert catalog.profile_issues == {}
    assert catalog.profiles["balanced"]["general"].strategy == strategy


def test_weighted_profile_entry_keeps_weights_in_table_order(tmp_path) -> None:
    text = _global(
        target_extra='\n[[targets]]\nid = "secondary"\nbackend = "codex"\n',
        profile_extra=(
            'general = { targets = ["primary", "secondary"], strategy = "weighted", '
            'weights = { secondary = 3, primary = 1 } }'
        ),
    )
    catalog = _load_global(tmp_path, text)

    assert catalog.profile_issues == {}
    selection = catalog.profiles["balanced"]["general"]
    assert selection.weights == (("secondary", 3), ("primary", 1))
    assert selection in {selection}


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
impl = { targets = ["primary"], timeout_s = 30, strategy = "round-robin" }
review = { targets = ["primary"], strategy = "round-robin" }
advise = { targets = ["primary"], strategy = "round-robin" }

[profiles.child]
extends = "base"
review = "secondary"
advise = { targets = ["secondary"], strategy = "quota-first" }
""",
    )
    assert catalog.profile_issues == {}
    inherited = catalog.profiles["child"]["impl"]
    assert inherited.targets == ("primary",)
    assert inherited.timeout_s == 30
    assert inherited.strategy == "round-robin"
    remapped = catalog.profiles["child"]["review"]
    assert remapped.targets == ("secondary",)
    assert remapped.strategy == "quota-first"
    overridden = catalog.profiles["child"]["advise"]
    assert overridden.targets == ("secondary",)
    assert overridden.strategy == "quota-first"

    project = _load_project(
        tmp_path,
        catalog,
        '[profiles.local]\nextends = "base"\nreview = ["secondary"]\n',
    )
    assert project.profile_issues == {}
    assert project.profiles["local"]["impl"].strategy == "round-robin"
    assert project.profiles["local"]["review"].strategy == "quota-first"


@pytest.mark.parametrize(
    "entry",
    ['"primary"', '["primary"]', '{ targets = ["primary"] }'],
    ids=["string", "list", "table"],
)
def test_profile_entry_uses_daemon_default_strategy(tmp_path: Path, entry: str) -> None:
    text = _global(profile_extra=f"general = {entry}").replace(
        "[daemon]\n", '[daemon]\ndefault_strategy = "round-robin"\n',
    )
    config = _load_global(tmp_path, text)

    assert config.default_strategy == "round-robin"
    assert config.profiles["balanced"]["general"].strategy == "round-robin"


def test_explicit_profile_strategy_wins_over_daemon_default_strategy(tmp_path: Path) -> None:
    text = _global(
        profile_extra='general = { targets = ["primary"], strategy = "quota-first" }',
    ).replace("[daemon]\n", '[daemon]\ndefault_strategy = "round-robin"\n')
    config = _load_global(tmp_path, text)

    assert config.profiles["balanced"]["general"].strategy == "quota-first"


def test_project_profile_entry_uses_global_daemon_default_strategy(tmp_path: Path) -> None:
    global_config = _load_global(
        tmp_path,
        _global().replace("[daemon]\n", '[daemon]\ndefault_strategy = "round-robin"\n'),
    )
    project = _load_project(tmp_path, global_config, '[profiles.local]\ngeneral = "primary"\n')

    assert project.default_strategy == "round-robin"
    assert project.profiles["local"]["general"].strategy == "round-robin"


def test_child_profile_inherits_parent_entry_with_daemon_default_strategy(tmp_path: Path) -> None:
    text = _global(sections='[profiles.child]\nextends = "balanced"\n').replace(
        "[daemon]\n", '[daemon]\ndefault_strategy = "round-robin"\n',
    )
    config = _load_global(tmp_path, text)

    assert config.profiles["balanced"]["advise"].strategy == "round-robin"
    assert config.profiles["child"]["advise"] == config.profiles["balanced"]["advise"]


def test_omitting_daemon_default_strategy_keeps_quota_first(tmp_path: Path) -> None:
    config = _load_global(tmp_path, _global())

    assert config.default_strategy == "quota-first"
    assert config.profiles["balanced"]["advise"].strategy == "quota-first"


def test_daemon_weighted_default_strategy_does_not_allow_implicit_weighted_entries(
    tmp_path: Path,
) -> None:
    text = _global(
        profile_extra='general = { targets = ["primary"], weights = { primary = 1 } }',
    ).replace("[daemon]\n", '[daemon]\ndefault_strategy = "weighted"\n')
    config = _load_global(tmp_path, text)

    assert config.profile_issues[("balanced", "general")].code == "weights_strategy_mismatch"
    assert "general" not in config.profiles["balanced"]


@pytest.mark.parametrize("value", ['"random"', "5"], ids=["unknown", "integer"])
def test_invalid_daemon_default_strategy_lists_supported_strategies(
    tmp_path: Path, value: str
) -> None:
    text = _global().replace("[daemon]\n", f"[daemon]\ndefault_strategy = {value}\n")
    with pytest.raises(ConfigurationLoadError) as caught:
        _load_global(tmp_path, text)

    assert caught.value.payload()["code"] == "config_invalid"
    (issue,) = caught.value.issues
    assert issue.loc == ("daemon", "default_strategy")
    assert "[daemon].default_strategy" in issue.msg
    for strategy in ("quota-first", "round-robin", "quota-balanced", "weighted", "least-active"):
        assert strategy in issue.msg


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


def test_daemon_quota_poll_interval_s_defaults_to_300_and_accepts_override(tmp_path) -> None:
    assert _load_global(tmp_path, _global()).quota_poll_interval_s == 300
    custom = _load_global(
        tmp_path,
        _global().replace('default_profile = "balanced"', 'default_profile = "balanced"\nquota_poll_interval_s = 60'),
    )
    assert custom.quota_poll_interval_s == 60


@pytest.mark.parametrize("raw_value", ["0", "-1", '"300"'], ids=["zero", "negative", "string"])
def test_daemon_quota_poll_interval_s_rejects_non_positive_and_non_int(tmp_path, raw_value: str) -> None:
    text = _global().replace(
        'default_profile = "balanced"',
        f'default_profile = "balanced"\nquota_poll_interval_s = {raw_value}',
    )
    with pytest.raises(ValueError) as caught:
        _load_global(tmp_path, text)
    assert [loc for _, loc in _issues(caught)] == [("daemon", "quota_poll_interval_s")]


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


def test_remote_overlay_retries_after_global_reload_without_holding_lock(tmp_path, monkeypatch) -> None:
    import base64
    import threading

    from refract.config.catalog import Catalog
    from refract.models import ProjectView

    initial = _load_global(tmp_path, _global(sections='[[remotes]]\nid = "example"\nbase_dir = "old"\n'))
    lock = threading.RLock()
    catalogs = Catalog(initial, lock, lambda config: None)
    calls = []

    async def read(host, operation, payload, *, timeout_s):
        acquired = []
        def check_lock():
            ok = lock.acquire(timeout=0.2)
            acquired.append(ok)
            if ok:
                lock.release()
        thread = threading.Thread(target=check_lock)
        thread.start()
        thread.join()
        assert acquired == [True]
        calls.append(host.base_dir)
        if len(calls) == 1:
            initial.config_path.write_text(
                _global(target_extra='env = { GLOBAL = "new" }',
                        sections='[[remotes]]\nid = "example"\nbase_dir = "new"\n'), encoding="utf-8"
            )
        data = b'[[targets]]\nid = "primary"\nenv = { LOCAL = "overlay" }\n'
        return {"files": {".refract/config.toml": base64.b64encode(data).decode()}}

    monkeypatch.setattr("refract.config.catalog.call", read)
    project = ProjectView(id="p", root="ssh://example/project", created_at="")
    env, _ = catalogs.resolve_target_environment(project, "primary")
    assert calls == ["old", "new"]
    assert env == {"GLOBAL": "new", "LOCAL": "overlay"}


def test_runtime_project_paths_and_probe_use_reloaded_config(tmp_path, monkeypatch) -> None:
    from refract.models import ProjectView
    from refract.runtime import Runtime

    monkeypatch.setenv("REFRACT_HOME", str(tmp_path / "home"))
    initial = _load_global(tmp_path, _global(sections='[[remotes]]\nid = "example"\nbase_dir = "old"\n'))
    runtime = Runtime(initial)
    initial.config_path.write_text(
        _global(sections='[[remotes]]\nid = "example"\nbase_dir = "new"\n'), encoding="utf-8"
    )
    project = ProjectView(id="p", root="ssh://example/project", created_at="")
    monkeypatch.setattr("refract.runtime.resolve_project", lambda db, config, path: (config, path))
    config, path = runtime.resolve_project(project.root)
    assert config.remote_host("example").base_dir == "new"
    assert path == project.root
    monkeypatch.setattr(runtime.database, "project", lambda project_id: project)
    assert runtime._project_catalog("p", lambda root: root) == project.root
    runtime.database.close()


def test_remote_revision_follows_the_global_target_environment(tmp_path, monkeypatch) -> None:
    import base64
    import threading

    from refract.config.catalog import Catalog
    from refract.models import ProjectView

    initial = _load_global(tmp_path, _global(target_extra='env = { GLOBAL = "old" }', sections='[[remotes]]\nid = "example"\n'))
    catalogs = Catalog(initial, threading.RLock(), lambda config: None)
    data = b'[[targets]]\nid = "primary"\nenv = { LOCAL = "overlay" }\n'

    async def read(host, operation, payload, *, timeout_s):
        return {"files": {".refract/config.toml": base64.b64encode(data).decode()}}

    monkeypatch.setattr("refract.config.catalog.call", read)
    project = ProjectView(id="p", root="ssh://example/project", created_at="")
    _, before = catalogs.resolve_target_environment(project, "primary")
    initial.config_path.write_text(
        _global(target_extra='env = { GLOBAL = "rotated" }', sections='[[remotes]]\nid = "example"\n'), encoding="utf-8"
    )
    env, after = catalogs.resolve_target_environment(project, "primary")
    assert env == {"GLOBAL": "rotated", "LOCAL": "overlay"}
    assert before != after
