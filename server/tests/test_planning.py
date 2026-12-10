from __future__ import annotations

from dataclasses import replace

import pytest

from refract.config import load_config
from refract.runner.planning import (
    execution_plan_data,
    parse_execution_plan,
    resolve_execution_plan,
    target_execution_key,
)
from tests.orchestration_helpers import config


def test_plan_snapshots_one_workflow_selection(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("implement", catalog, "balanced")
    data = execution_plan_data(plan)
    assert data["profile"] == "balanced"
    assert data["agent"] == "worker-implement"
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
    plan = resolve_execution_plan("implement", catalog, "balanced")
    data = execution_plan_data(plan)
    assert "context_window" not in data["targets"][0]
    data["targets"][0]["context_window"] = 200000
    assert parse_execution_plan(data) == plan


def test_other_plan_snapshot_round_trips(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("other", catalog, "balanced")
    data = execution_plan_data(plan)

    assert data["agent"] == "general"
    assert parse_execution_plan(data) == plan


def test_legacy_plan_target_capabilities_still_parse(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("implement", catalog, "balanced")
    data = execution_plan_data(plan)
    data["targets"][0]["capabilities"] = ["code"]

    assert parse_execution_plan(data) == plan


def test_plan_environment_marker_is_structural_and_legacy_absence_is_empty(tmp_path) -> None:
    from dataclasses import replace

    catalog = config(tmp_path / "home")
    target = replace(catalog.targets[0], env={"LOCAL": "SYNTHETIC_TEMPLATE"})
    catalog = replace(catalog, targets=(target,))
    plan = resolve_execution_plan("implement", catalog, "balanced")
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
adviser = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)

    assert resolve_execution_plan("consult", catalog, "consult-only")
    implement = "implement"
    other = "other"
    with pytest.raises(ValueError, match="does not map agent 'implement'"):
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
worker-implement = "primary"
code-review = "primary"
adviser = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    plan = resolve_execution_plan("implement", catalog, "balanced")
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
    plan = resolve_execution_plan("implement", catalog, "balanced")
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
worker-implement = "primary"
code-review = "primary"
adviser = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    plan = resolve_execution_plan("implement", catalog, "balanced")
    data = execution_plan_data(plan)
    mutate(data)
    with pytest.raises(ValueError):
        parse_execution_plan(data)


def _agent(name: str, fallback: str | None = None):
    from pathlib import Path

    from refract.agents import AgentDefinition

    return AgentDefinition(name, "Agent.", "global", None, "Body.", Path(f"/agents/{name}.md"), fallback)


def _issue(code: str, loc: tuple[str, ...]):
    from refract.config.inspection import make_issue

    return make_issue(code, loc)


def test_agent_without_a_route_uses_its_fallback_route(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    agents = {"frontend": _agent("frontend", "worker-implement"), "worker-implement": _agent("worker-implement")}

    plan = resolve_execution_plan("frontend", catalog, "balanced", agents)

    assert (plan.agent, plan.route_agent) == ("frontend", "worker-implement")
    assert plan.selection == catalog.profiles["balanced"]["worker-implement"]
    assert execution_plan_data(plan)["route_agent"] == "worker-implement"
    assert parse_execution_plan(execution_plan_data(plan)) == plan


def test_direct_route_wins_over_the_fallback(tmp_path) -> None:
    from dataclasses import replace

    from refract.config import TargetSelection

    catalog = config(tmp_path / "home")
    own = TargetSelection(("primary",), 7)
    catalog = replace(catalog, profiles={"balanced": {**catalog.profiles["balanced"], "frontend": own}})
    agents = {"frontend": _agent("frontend", "worker-implement"), "worker-implement": _agent("worker-implement")}

    plan = resolve_execution_plan("frontend", catalog, "balanced", agents)

    assert (plan.route_agent, plan.selection) == ("frontend", own)


def test_unrouted_agent_names_the_agent_and_its_fallback(tmp_path) -> None:
    from refract.runner.planning import AgentUnroutedError

    catalog = config(tmp_path / "home")
    agents = {"frontend": _agent("frontend", "other-agent"), "other-agent": _agent("other-agent")}

    with pytest.raises(AgentUnroutedError) as raised:
        resolve_execution_plan("frontend", catalog, "balanced", agents)

    assert "'frontend'" in str(raised.value)
    assert "'other-agent'" in str(raised.value)


def test_fallback_goes_one_level_only(tmp_path) -> None:
    from refract.runner.planning import AgentUnroutedError

    catalog = config(tmp_path / "home")
    agents = {
        "frontend": _agent("frontend", "middle"),
        "middle": _agent("middle", "worker-implement"),
        "worker-implement": _agent("worker-implement"),
    }

    with pytest.raises(AgentUnroutedError):
        resolve_execution_plan("frontend", catalog, "balanced", agents)


def test_agent_without_a_fallback_is_unrouted_as_before(tmp_path) -> None:
    from refract.runner.planning import AgentUnroutedError

    catalog = config(tmp_path / "home")

    with pytest.raises(AgentUnroutedError, match="does not map agent 'frontend'"):
        resolve_execution_plan("frontend", catalog, "balanced", {"frontend": _agent("frontend")})


def test_undefined_fallback_agent_is_a_config_error_at_the_fallback_loc(tmp_path) -> None:
    from refract.runner.planning import PlanConfigError

    catalog = config(tmp_path / "home")

    with pytest.raises(PlanConfigError) as raised:
        resolve_execution_plan("frontend", catalog, "balanced", {"frontend": _agent("frontend", "ghost")})

    assert "loc=fallback" in str(raised.value)
    assert "/agents/frontend.md" in str(raised.value)


def test_unknown_profile_still_reports_unknown_profile(tmp_path) -> None:
    with pytest.raises(ValueError, match="Unknown profile: nope"):
        resolve_execution_plan("worker-implement", config(tmp_path / "home"), "nope", {})


@pytest.mark.parametrize(
    ("issue_key", "agent"),
    [
        (None, "worker-implement"),
        ("frontend", "frontend"),
        ("worker-implement", "frontend"),
        ("worker-implement", "worker-implement"),
    ],
    ids=["profile-issue", "entry-issue-for-the-agent", "entry-issue-for-the-fallback", "entry-issue-beats-a-direct-route"],
)
def test_profile_and_entry_issues_stop_routing_with_their_loc(tmp_path, issue_key, agent) -> None:
    from dataclasses import replace

    from refract.runner.planning import PlanConfigError

    loc = ("profiles", "balanced", issue_key or "extends")
    catalog = replace(
        config(tmp_path / "home"), profile_issues={("balanced", issue_key): _issue("unknown_target", loc)}
    )
    agents = {"frontend": _agent("frontend", "worker-implement"), "worker-implement": _agent("worker-implement")}

    with pytest.raises(PlanConfigError) as raised:
        resolve_execution_plan(agent, catalog, "balanced", agents)

    assert f"loc={'.'.join(loc)}" in str(raised.value)


def test_profile_issue_for_an_unmapped_profile_is_not_unknown_profile(tmp_path) -> None:
    from dataclasses import replace

    from refract.runner.planning import PlanConfigError

    issue = _issue("unknown_parent", ("profiles", "broken", "extends"))
    catalog = replace(config(tmp_path / "home"), profile_issues={("broken", None): issue})

    with pytest.raises(PlanConfigError, match="loc=profiles.broken.extends"):
        resolve_execution_plan("worker-implement", catalog, "broken", {})


def test_stored_plan_without_route_agent_reads_as_the_agent(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("worker-implement", catalog, "balanced")
    data = execution_plan_data(plan)
    del data["route_agent"]

    assert parse_execution_plan(data).route_agent == "worker-implement"


def test_plan_rejects_an_invalid_route_agent(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("worker-implement", catalog, "balanced"))
    data["route_agent"] = "../x"

    with pytest.raises(ValueError):
        parse_execution_plan(data)


def test_plan_review_of_and_excluded_targets_round_trip(tmp_path) -> None:
    from dataclasses import replace

    catalog = config(tmp_path / "home")
    base = resolve_execution_plan("code-review", catalog, "balanced")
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
    data = execution_plan_data(resolve_execution_plan("code-review", catalog, "balanced"))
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
    data = execution_plan_data(resolve_execution_plan("code-review", catalog, "balanced"))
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
worker-implement = { targets = ["primary"], timeout_s = 45, reasoning = "high" }
code-review = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    assert catalog.profile_issues == {}

    plan = resolve_execution_plan("worker-implement", catalog, "balanced")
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

    legacy = execution_plan_data(resolve_execution_plan("code-review", catalog, "balanced"))
    legacy["selection"].pop("reasoning", None)
    assert parse_execution_plan(legacy).selection.reasoning == ""


def test_plan_parses_selection_reasoning_from_serialized_dict(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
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
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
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
worker-implement = "primary"
""",
        encoding="utf-8",
    )
    override_path = tmp_path / "override.toml"
    override_path.write_text(
        plain_path.read_text(encoding="utf-8").replace(
            'worker-implement = "primary"',
            'worker-implement = { targets = ["primary"], reasoning = "high" }',
        ),
        encoding="utf-8",
    )
    plain_catalog = load_config(plain_path)
    override_catalog = load_config(override_path)
    assert override_catalog.profile_issues == {}

    plan_plain = resolve_execution_plan("worker-implement", plain_catalog, "balanced")
    plan_override = resolve_execution_plan("worker-implement", override_catalog, "balanced")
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
    base = resolve_execution_plan("implement", catalog, "balanced")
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
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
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
worker-implement = { targets = ["primary"], timeout_s = 45, strategy = "round-robin" }
code-review = "primary"
""",
        encoding="utf-8",
    )
    catalog = load_config(path)
    assert catalog.profile_issues == {}

    plan = resolve_execution_plan("worker-implement", catalog, "balanced")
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

    legacy = execution_plan_data(resolve_execution_plan("code-review", catalog, "balanced"))
    legacy["selection"].pop("strategy", None)
    assert parse_execution_plan(legacy).selection.strategy == "quota-first"

    explicit = dict(legacy)
    explicit["selection"] = {**legacy["selection"], "strategy": "quota-first"}
    assert parse_execution_plan(explicit).selection.strategy == "quota-first"


@pytest.mark.parametrize("strategy", ["quota-balanced", "weighted", "least-active"])
def test_plan_accepts_new_selection_strategies(tmp_path, strategy: str) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
    data["selection"]["strategy"] = strategy

    assert parse_execution_plan(data).selection.strategy == strategy


def test_plan_selection_weights_round_trip(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    plan = resolve_execution_plan("implement", catalog, "balanced")
    selection = replace(plan.selection, strategy="weighted", weights=(("primary", 3),))
    plan = replace(plan, selection=selection)

    data = execution_plan_data(plan)

    assert data["selection"].get("weights") == {"primary": 3}
    assert parse_execution_plan(data) == plan


def test_plan_keeps_weights_for_targets_removed_from_the_selection(tmp_path) -> None:
    catalog = config(tmp_path / "home")
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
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
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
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
    data = execution_plan_data(resolve_execution_plan("implement", catalog, "balanced"))
    data["selection"]["strategy"] = bad_strategy

    with pytest.raises(ValueError, match="invalid target selection"):
        parse_execution_plan(data)
