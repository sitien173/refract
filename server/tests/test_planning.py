from __future__ import annotations

from dataclasses import replace

import pytest

from refract.config import TargetConfig, load_config
from refract.config.models import RemoteHostConfig
from refract.runner.planning import (
    AgentUnroutedError,
    execution_plan_data,
    located_plan,
    parse_execution_plan,
    resolve_execution_plan,
    target_execution_key,
)
from tests.orchestration_helpers import config


def test_plan_snapshots_one_workflow_selection(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    assert data["profile"] == "balanced"
    assert data["agent"] == "impl"
    assert data["selection"] == {
        "targets": ["primary"],
        "timeout_s": 0,
        "reasoning": "",
        "strategy": "quota-first",
    }
    assert "capabilities" not in data["targets"][0]
    restored = parse_execution_plan(data)
    assert restored.selection.weights == ()
    assert restored == plan
    assert execution_plan_data(restored) == data


def test_plan_ignores_legacy_persisted_context_window(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    assert "context_window" not in data["targets"][0]
    data["targets"][0]["context_window"] = 200000
    assert parse_execution_plan(data) == plan


def test_stored_plan_with_removed_target_keys_parses(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    assert "backend_profile" not in data["targets"][0]
    assert "system_prompt" not in data["targets"][0]
    data["targets"][0].update(backend_profile="old", system_prompt="old prompt")
    assert parse_execution_plan(data) == plan


def test_target_key_is_stable_after_removed_target_keys() -> None:
    target = TargetConfig(id="primary", backend="codex", model="m", reasoning="high")
    assert target_execution_key(target) == "primary:5dd1673af6afe200"


def test_other_plan_snapshot_round_trips(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("general", catalog, "balanced")
    data = execution_plan_data(plan)

    assert data["agent"] == "general"
    assert parse_execution_plan(data) == plan


def test_legacy_plan_target_capabilities_still_parse(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    data["targets"][0]["capabilities"] = ["code"]

    assert parse_execution_plan(data) == plan


def test_plan_environment_marker_is_structural_and_legacy_absence_is_empty(tmp_path) -> None:
    from dataclasses import replace

    catalog = config(tmp_path / "home")
    target = replace(catalog.targets[0], env={"LOCAL": "SYNTHETIC_TEMPLATE"})
    catalog = replace(catalog, targets=(target,))
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)

    assert data["environment_targets"] == [target.id]
    assert "SYNTHETIC_TEMPLATE" not in str(data)
    restored = parse_execution_plan(data)
    assert restored.environment_targets == (target.id,)
    assert not restored.target(target.id).env
    data.pop("environment_targets")
    assert parse_execution_plan(data).environment_targets == ()


@pytest.mark.parametrize("marker", ["primary", ["primary", "primary"], ["unknown"], [1]])
def test_plan_rejects_invalid_environment_marker(tmp_path, marker) -> None:
    data = execution_plan_data(resolve_execution_plan("review", config(tmp_path / "home"), "balanced"))
    data["environment_targets"] = marker
    with pytest.raises(ValueError, match="environment metadata"):
        parse_execution_plan(data)


def test_plan_rejects_legacy_multi_workflow_shape(tmp_path) -> None:
    data = execution_plan_data(resolve_execution_plan("review", config(tmp_path / "home"), "balanced"))
    data.pop("selection")
    data["workflows"] = {"review": "primary"}
    with pytest.raises(ValueError, match="selection"):
        parse_execution_plan(data)


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("backend", "unknown"),
        ("max_concurrency", 0),
        ("isolated", True),
        ("read_only", True),
        ("args", [1]),
    ],
)
def test_plan_rejects_invalid_persisted_targets(tmp_path, field, value) -> None:
    data = execution_plan_data(
        resolve_execution_plan("review", config(tmp_path / "home"), "balanced")
    )
    data["targets"][0][field] = value

    with pytest.raises(ValueError, match="invalid target"):
        parse_execution_plan(data)


def test_plan_rejects_duplicate_target_identifiers(tmp_path) -> None:
    data = execution_plan_data(
        resolve_execution_plan("review", config(tmp_path / "home"), "balanced")
    )
    data["targets"].append(dict(data["targets"][0]))

    with pytest.raises(ValueError, match="unique"):
        parse_execution_plan(data)


def test_partial_profile_rejects_only_unmapped_workflow_at_plan_resolution(tmp_path) -> None:
    path = tmp_path / "config.toml"
    path.write_text(
        """schema_version = 4

[daemon]
default_profile = "consult-only"

[[targets]]
id = "primary"
backend = "codex"

[profiles.consult-only]
advise = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)

    assert resolve_execution_plan("advise", catalog, "consult-only")
    implement = "impl"
    other = "other"
    with pytest.raises(ValueError, match="does not map agent 'impl'"):
        resolve_execution_plan(implement, catalog, "consult-only")
    with pytest.raises(ValueError, match="does not map agent 'other'"):
        resolve_execution_plan(other, catalog, "consult-only")


def test_custom_target_args_round_trip_in_plan() -> None:
    from refract.config import TargetConfig, TargetSelection
    from refract.runner.planning import ExecutionPlan

    target = TargetConfig(
        id="native-with-custom-args",
        backend="pi",
        args=("--verbose", "--system-prompt", "advisory only"),
    )
    plan = ExecutionPlan(
        profile="balanced",
        agent="review",
        selection=TargetSelection((target.id,)),
        targets=(target,),
    )
    restored = parse_execution_plan(execution_plan_data(plan))
    assert restored.target(target.id).args == target.args


@pytest.mark.parametrize(
    "native_args",
    [
        ("--export", "export.html"),
        ("install", "example-source"),
        ("--tools", "read,bash,edit,write"),
    ],
)
def test_pi_native_args_round_trip_in_plan(native_args: tuple[str, ...]) -> None:
    from refract.config import TargetConfig, TargetSelection
    from refract.runner.planning import ExecutionPlan

    target = TargetConfig(
        id="pi-with-native-args",
        backend="pi",
        args=native_args,
    )
    plan = ExecutionPlan(
        profile="balanced",
        agent="review",
        selection=TargetSelection((target.id,)),
        targets=(target,),
    )
    restored = parse_execution_plan(execution_plan_data(plan))
    assert restored.target(target.id).args == native_args


def test_plan_snapshots_retry_policy_and_survives_config_edits(tmp_path) -> None:
    from refract.config import RetryPolicy
    path = tmp_path / "config.toml"
    path.write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"
retry = { attempts = 2, codes = ["service_error"], patterns = ["temporarily unavailable"] }

[profiles.balanced]
impl = "primary"
review = "primary"
advise = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    plan = resolve_execution_plan("impl", catalog, "balanced")
    policy = plan.target("primary").retry
    assert policy == RetryPolicy(2, ("service_error",), ("temporarily unavailable",))

    # Round trip serialization
    data = execution_plan_data(plan)
    assert data["targets"][0]["retry"] == {
        "attempts": 2,
        "codes": ["service_error"],
        "patterns": ["temporarily unavailable"],
    }
    restored = parse_execution_plan(data)
    assert restored == plan
    assert restored.target("primary").retry == policy

    # Config edits do not affect existing plan snapshot
    path.write_text(path.read_text(encoding="utf-8").replace("attempts = 2", "attempts = 5"), encoding="utf-8")
    assert load_config(path).targets[0].retry.attempts == 5
    assert plan.target("primary").retry == policy
    assert restored.target("primary").retry == policy


def test_plan_without_retry_defaults_to_no_retry(tmp_path) -> None:
    from refract.config import RetryPolicy
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    data["targets"][0].pop("retry", None)

    restored = parse_execution_plan(data)
    assert restored.target("primary").retry == RetryPolicy(attempts=0, codes=(), patterns=())


@pytest.mark.parametrize(
    ("mutate"),
    [
        lambda d: d["targets"][0].update(retry="not a dict"),
        lambda d: d["targets"][0].update(retry=2),
        lambda d: d["targets"][0]["retry"].update(attempts=-1),
        lambda d: d["targets"][0]["retry"].update(attempts="2"),
        lambda d: d["targets"][0]["retry"].update(attempts=True),
        lambda d: d["targets"][0]["retry"].update(codes="not a list"),
        lambda d: d["targets"][0]["retry"].update(codes=[123]),
        lambda d: d["targets"][0]["retry"].update(codes=[""]),
        lambda d: d["targets"][0]["retry"].update(patterns=[False]),
        lambda d: d["targets"][0]["retry"].update(patterns=[""]),
        lambda d: d["targets"][0]["retry"].update(unknown_field="boom"),
    ],
)
def test_plan_rejects_malformed_persisted_retry_data(tmp_path, mutate) -> None:
    path = tmp_path / "config.toml"
    path.write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"
retry = { attempts = 2, codes = ["service_error"] }

[profiles.balanced]
impl = "primary"
review = "primary"
advise = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    mutate(data)
    with pytest.raises(ValueError):
        parse_execution_plan(data)


def _issue(code: str, loc: tuple[str, ...]):
    from refract.config.inspection import make_issue

    return make_issue(code, loc)


def test_an_unmapped_agent_is_unrouted(tmp_path) -> None:
    from refract.runner.planning import AgentUnroutedError

    catalog = config(tmp_path / "home")

    with pytest.raises(AgentUnroutedError, match="does not map agent 'frontend'"):
        resolve_execution_plan("frontend", catalog, "balanced")


def test_unknown_profile_still_reports_unknown_profile(tmp_path) -> None:
    with pytest.raises(ValueError, match="Unknown profile: nope"):
        resolve_execution_plan("impl", config(tmp_path / "home"), "nope")


@pytest.mark.parametrize(
    ("issue_key", "agent"),
    [
        (None, "impl"),
        ("frontend", "frontend"),
        ("impl", "impl"),
    ],
    ids=["profile-issue", "entry-issue-for-the-agent", "entry-issue-beats-a-direct-route"],
)
def test_profile_and_entry_issues_stop_routing_with_their_loc(tmp_path, issue_key, agent) -> None:
    from dataclasses import replace

    from refract.runner.planning import PlanConfigError

    loc = ("profiles", "balanced", issue_key or "extends")
    catalog = replace(
        config(tmp_path / "home"), profile_issues={("balanced", issue_key): _issue("unknown_target", loc)}
    )
    with pytest.raises(PlanConfigError) as raised:
        resolve_execution_plan(agent, catalog, "balanced")

    assert f"loc={'.'.join(loc)}" in str(raised.value)


def test_profile_issue_for_an_unmapped_profile_is_not_unknown_profile(tmp_path) -> None:
    from dataclasses import replace

    from refract.runner.planning import PlanConfigError

    issue = _issue("unknown_parent", ("profiles", "broken", "extends"))
    catalog = replace(config(tmp_path / "home"), profile_issues={("broken", None): issue})

    with pytest.raises(PlanConfigError, match="loc=profiles.broken.extends"):
        resolve_execution_plan("impl", catalog, "broken")


def test_plan_review_of_and_excluded_targets_round_trip(tmp_path) -> None:
    from dataclasses import replace

    catalog = config(tmp_path / "home")
    base = resolve_execution_plan("review", catalog, "balanced")
    plain_data = execution_plan_data(base)
    assert "review_of" not in plain_data
    assert "excluded_targets" not in plain_data
    assert parse_execution_plan(plain_data) == base

    reviewed = replace(base, review_of=("job-1", "job-2"), excluded_targets=("author-target",))
    data = execution_plan_data(reviewed)
    assert data["review_of"] == ["job-1", "job-2"]
    assert data["excluded_targets"] == ["author-target"]
    assert parse_execution_plan(data) == reviewed

    no_exclusions = replace(base, review_of=("job-1",), excluded_targets=())
    no_exclusions_data = execution_plan_data(no_exclusions)
    assert no_exclusions_data["review_of"] == ["job-1"]
    assert no_exclusions_data["excluded_targets"] == []
    assert parse_execution_plan(no_exclusions_data) == no_exclusions


def test_stored_plan_without_review_of_keys_parses_with_empty_defaults(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("review", catalog, "balanced"))
    data.pop("review_of", None)
    data.pop("excluded_targets", None)

    restored = parse_execution_plan(data)
    assert restored.review_of == ()
    assert restored.excluded_targets == ()


@pytest.mark.parametrize("field", ["review_of", "excluded_targets"])
@pytest.mark.parametrize(
    "bad_value",
    ["job-1", [1], [""], ["dup", "dup"]],
    ids=["not-a-list", "non-string-item", "empty-string", "duplicate-item"],
)
def test_plan_rejects_invalid_review_metadata(tmp_path, field, bad_value) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("review", catalog, "balanced"))
    data[field] = bad_value

    with pytest.raises(ValueError, match=field):
        parse_execution_plan(data)


def test_plan_selection_reasoning_round_trips_and_omitted_key_parses_empty(tmp_path) -> None:
    path = tmp_path / "config.toml"
    path.write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
impl = { targets = ["primary"], timeout_s = 45, reasoning = "high" }
review = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    assert catalog.profile_issues == {}

    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    assert data["selection"] == {
        "targets": ["primary"],
        "timeout_s": 45,
        "reasoning": "high",
        "strategy": "quota-first",
    }
    restored = parse_execution_plan(data)
    assert restored == plan
    assert restored.selection.reasoning == "high"

    legacy = execution_plan_data(resolve_execution_plan("review", catalog, "balanced"))
    legacy["selection"].pop("reasoning", None)
    assert parse_execution_plan(legacy).selection.reasoning == ""


def test_plan_parses_selection_reasoning_from_serialized_dict(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["reasoning"] = "xhigh"

    restored = parse_execution_plan(data)
    assert getattr(restored.selection, "reasoning", None) == "xhigh"

    data["selection"].pop("reasoning", None)
    assert getattr(parse_execution_plan(data).selection, "reasoning", None) == ""


@pytest.mark.parametrize(
    "bad_reasoning",
    [123, True, ["high"], {"level": "high"}],
    ids=["int", "bool", "list", "dict"],
)
def test_plan_rejects_non_string_selection_reasoning(tmp_path, bad_reasoning) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["reasoning"] = bad_reasoning

    with pytest.raises(ValueError, match="invalid target selection"):
        parse_execution_plan(data)


def test_target_execution_key_is_unchanged_by_selection_reasoning(tmp_path) -> None:
    plain_path = tmp_path / "plain.toml"
    plain_path.write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"
model = "gpt-6-astra"
reasoning = "medium"

[profiles.balanced]
impl = "primary"
""",
        encoding="utf-8",
    )
    override_path = tmp_path / "override.toml"
    override_path.write_text(
        plain_path.read_text(encoding="utf-8").replace(
            'impl = "primary"',
            'impl = { targets = ["primary"], reasoning = "high" }',
        ),
        encoding="utf-8",
    )
    plain_catalog = load_config(plain_path)
    override_catalog = load_config(override_path)
    assert override_catalog.profile_issues == {}

    plan_plain = resolve_execution_plan("impl", plain_catalog, "balanced")
    plan_override = resolve_execution_plan("impl", override_catalog, "balanced")
    assert plan_plain.selection.reasoning == ""
    assert plan_override.selection.reasoning == "high"
    assert (
        execution_plan_data(plan_override)["targets"]
        == execution_plan_data(plan_plain)["targets"]
    )
    assert target_execution_key(plan_override.target("primary")) == target_execution_key(
        plan_plain.target("primary")
    )


def test_plan_model_overrides_round_trip_and_omitted_key_parses_empty(tmp_path) -> None:
    from dataclasses import replace

    catalog = config(tmp_path / "home")
    base = resolve_execution_plan("impl", catalog, "balanced")
    plain_data = execution_plan_data(base)
    assert "model_overrides" not in plain_data
    assert base.model_overrides == {}
    assert parse_execution_plan(plain_data) == base

    overridden = replace(base, model_overrides={"primary": "Gemini 4 Argon (Medium)"})
    data = execution_plan_data(overridden)
    assert data["model_overrides"] == {"primary": "Gemini 4 Argon (Medium)"}
    assert data["targets"] == plain_data["targets"]
    restored = parse_execution_plan(data)
    assert restored == overridden
    assert restored.model_overrides == {"primary": "Gemini 4 Argon (Medium)"}
    assert target_execution_key(restored.target("primary")) == target_execution_key(
        base.target("primary")
    )

    data.pop("model_overrides")
    assert parse_execution_plan(data).model_overrides == {}


@pytest.mark.parametrize(
    "bad_overrides",
    [
        ["primary"],
        {"primary": 1},
        {"primary": ""},
        {"": "Gemini 4 Argon (Medium)"},
        {"unknown": "Gemini 4 Argon (Medium)"},
    ],
    ids=["not-a-dict", "non-string-value", "empty-value", "empty-key", "unknown-target"],
)
def test_plan_rejects_invalid_model_overrides(tmp_path, bad_overrides) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["model_overrides"] = bad_overrides

    with pytest.raises(ValueError, match="model_overrides"):
        parse_execution_plan(data)


def test_plan_selection_strategy_round_trips_and_omitted_key_parses_quota_first(tmp_path) -> None:
    path = tmp_path / "config.toml"
    path.write_text(
        """schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
impl = { targets = ["primary"], timeout_s = 45, strategy = "round-robin" }
review = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    assert catalog.profile_issues == {}

    plan = resolve_execution_plan("impl", catalog, "balanced")
    data = execution_plan_data(plan)
    assert data["selection"] == {
        "targets": ["primary"],
        "timeout_s": 45,
        "reasoning": "",
        "strategy": "round-robin",
    }
    restored = parse_execution_plan(data)
    assert restored == plan
    assert restored.selection.strategy == "round-robin"

    legacy = execution_plan_data(resolve_execution_plan("review", catalog, "balanced"))
    legacy["selection"].pop("strategy", None)
    assert parse_execution_plan(legacy).selection.strategy == "quota-first"

    explicit = dict(legacy)
    explicit["selection"] = {**legacy["selection"], "strategy": "quota-first"}
    assert parse_execution_plan(explicit).selection.strategy == "quota-first"


@pytest.mark.parametrize("strategy", ["quota-balanced", "weighted", "least-active"])
def test_plan_accepts_new_selection_strategies(tmp_path, strategy: str) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["strategy"] = strategy

    assert parse_execution_plan(data).selection.strategy == strategy


def test_plan_selection_weights_round_trip(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("impl", catalog, "balanced")
    selection = replace(plan.selection, strategy="weighted", weights=(("primary", 3),))
    plan = replace(plan, selection=selection)

    data = execution_plan_data(plan)

    assert data["selection"].get("weights") == {"primary": 3}
    assert parse_execution_plan(data) == plan


def test_plan_keeps_weights_for_targets_removed_from_the_selection(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["strategy"] = "weighted"
    data["selection"]["weights"] = {"removed": 3, "primary": 1}

    restored = parse_execution_plan(data)

    assert restored.selection.weights == (("removed", 3), ("primary", 1))
    assert execution_plan_data(restored) == data


@pytest.mark.parametrize(
    "weight", [0, -1, True, 1.0, "1"], ids=["zero", "negative", "bool", "float", "string"],
)
def test_plan_rejects_invalid_selection_weights(tmp_path, weight: object) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["strategy"] = "weighted"
    data["selection"]["weights"] = {"primary": weight}

    with pytest.raises(ValueError, match="invalid target selection"):
        parse_execution_plan(data)


@pytest.mark.parametrize(
    "bad_strategy",
    ["random", "", "ROUND-ROBIN", None, 123, True, ["round-robin"]],
    ids=["unknown", "empty", "uppercase", "none", "int", "bool", "list"],
)
def test_plan_rejects_invalid_selection_strategy(tmp_path, bad_strategy) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("impl", catalog, "balanced"))
    data["selection"]["strategy"] = bad_strategy

    with pytest.raises(ValueError, match="invalid target selection"):
        parse_execution_plan(data)


def test_located_plan_keeps_targets_at_the_project_location(tmp_path) -> None:
    local = TargetConfig(id="local", backend="codex", env={"A": "1"})
    remote = TargetConfig(id="cc/opus", backend="claude", remote_id="homepc", env={"B": "2"})
    homepc = RemoteHostConfig("homepc")
    plan = resolve_execution_plan("impl", config(tmp_path / "home", (local, remote), (homepc,)), "balanced")
    on_host = located_plan(plan, "homepc")
    assert [target.id for target in on_host.targets] == ["cc/opus"]
    assert on_host.selection.targets == ("cc/opus",)
    assert on_host.environment_targets == ("cc/opus",)
    here = located_plan(plan, "")
    assert (here.selection.targets, here.environment_targets) == (("local",), ("local",))
    with pytest.raises(AgentUnroutedError, match="homepc"):
        located_plan(resolve_execution_plan("impl", config(tmp_path / "a", (local,)), "balanced"), "homepc")
    with pytest.raises(AgentUnroutedError, match="local"):
        located_plan(resolve_execution_plan("impl", config(tmp_path / "b", (remote,), (homepc,)), "balanced"), "")


def test_remote_id_changes_the_target_key() -> None:
    local = TargetConfig(id="primary", backend="codex", model="m", reasoning="high")
    assert target_execution_key(local) == "primary:5dd1673af6afe200"
    assert target_execution_key(replace(local, remote_id="homepc")) != target_execution_key(local)
