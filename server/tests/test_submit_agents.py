"""Submission checks for agents, seeding at runtime start, and doctor agent issues."""

from __future__ import annotations

import asyncio
import json
import uuid
from dataclasses import replace
from pathlib import Path

import pytest

from refract import cli
from refract.agents import MAX_RENDERED_BYTES, load_catalog
from refract.config.edit import ConfigDocument, EditError
from refract.models import OrchestrationError
from refract.runner.instructions import STEPS_INSTRUCTION
from refract.runtime import Runtime
from tests.orchestration_helpers import config as make_config
from tests.orchestration_helpers import register_project

STARTER_AGENTS = {"worker-implement.md", "code-review.md", "adviser.md", "general.md"}
STARTER_RULES = {"testing.md", "coding-style.md", "security.md"}


@pytest.fixture
def runtime(tmp_path: Path):
    instance = Runtime(make_config(tmp_path / "home"))
    yield instance
    asyncio.run(instance.close())


@pytest.fixture
def project(runtime: Runtime, tmp_path: Path):
    root = tmp_path / "project"
    root.mkdir()
    return register_project(runtime, str(root))


def _admit(runtime: Runtime, project, agent: str, profile: str = "") -> None:
    runtime.admission.prepare(str(uuid.uuid4()), project.id, agent, "Do the task.", profile=profile)


def _error(runtime: Runtime, project, agent: str, profile: str = "") -> OrchestrationError:
    with pytest.raises(OrchestrationError) as raised:
        _admit(runtime, project, agent, profile)
    return raised.value


def test_runtime_start_seeds_starter_agents_and_rules(runtime: Runtime) -> None:
    home = runtime.config.home
    assert {path.name for path in (home / "agents").iterdir()} == STARTER_AGENTS
    assert {path.name for path in (home / "rules").iterdir()} == STARTER_RULES


def test_seeding_keeps_an_existing_directory_unchanged(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    asyncio.run(Runtime(make_config(home)).close())
    assert list((home / "agents").iterdir()) == []
    assert {path.name for path in (home / "rules").iterdir()} == STARTER_RULES


def test_submit_accepts_a_starter_agent(runtime: Runtime, project) -> None:
    _admit(runtime, project, "code-review")


def test_unknown_agent_has_its_code_and_next_action(runtime: Runtime, project) -> None:
    error = _error(runtime, project, "missing-agent")
    assert error.code == "unknown_agent"
    assert error.next_action == "Call list and choose a listed agent."


def test_unrouted_agent_has_its_code_and_next_action(runtime: Runtime, project) -> None:
    (runtime.config.home / "agents" / "custom.md").write_text(
        "---\nname: custom\ndescription: Custom agent.\n---\nBody.\n", encoding="utf-8"
    )
    error = _error(runtime, project, "custom")
    assert error.code == "agent_unrouted"
    assert error.next_action == "Choose another profile, or add the agent to the profile."


def test_invalid_agent_file_reports_path_and_loc(runtime: Runtime, project) -> None:
    path = runtime.config.home / "agents" / "general.md"
    path.write_text("---\nname: general\ndescription: x\nrules: [missing]\n---\nBody.\n", encoding="utf-8")
    error = _error(runtime, project, "general")
    assert error.code == "config_invalid"
    assert error.next_action == "Fix the file named in loc."
    assert path.as_posix() in str(error)
    assert "loc=rules.missing" in str(error)


def test_oversized_instruction_text_is_config_invalid(runtime: Runtime, project) -> None:
    (runtime.config.home / "rules" / "huge.md").write_text("x" * 24_001, encoding="utf-8")
    error = _error(runtime, project, "adviser")
    assert error.code == "config_invalid"
    assert error.next_action == "Shorten the agent or its rules."


def test_instruction_text_that_fits_only_without_steps_instruction_is_config_invalid(
    runtime: Runtime, project
) -> None:
    steps_overhead = len(f"\n\n{STEPS_INSTRUCTION}".encode())
    adviser_path = runtime.config.home / "agents" / "adviser.md"

    def write_adviser(body: str) -> None:
        adviser_path.write_text(
            f"---\nname: adviser\ndescription: Adviser.\nrules: []\n---\n{body}\n",
            encoding="utf-8",
        )

    over_with_steps = "x" * (MAX_RENDERED_BYTES - steps_overhead + 1)
    assert len(over_with_steps.encode("utf-8")) < MAX_RENDERED_BYTES
    write_adviser(over_with_steps)
    error = _error(runtime, project, "adviser")
    assert error.code == "config_invalid"
    assert error.next_action == "Shorten the agent or its rules."

    exact_with_steps = "x" * (MAX_RENDERED_BYTES - steps_overhead)
    write_adviser(exact_with_steps)
    _admit(runtime, project, "adviser")

    prefix = "refract update-steps\n"
    already_mentions_command = prefix + ("x" * (MAX_RENDERED_BYTES - len(prefix.encode("utf-8"))))
    write_adviser(already_mentions_command)
    _admit(runtime, project, "adviser")


def test_legacy_agent_file_name_is_an_issue(tmp_path: Path) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    (home / "agents" / "review.md").write_text("---\nname: review\ndescription: Old.\n---\nBody.\n", encoding="utf-8")
    catalog = load_catalog(home)
    assert catalog.agents == {}
    assert "removed workflow name" in catalog.issues[0].msg


def test_editor_rejects_a_legacy_profile_key() -> None:
    document = ConfigDocument.parse(b'schema_version = 4\n\n[profiles.base]\nworker-implement = "a"\n')
    with pytest.raises(EditError):
        document.set_profile_agent("base", "review", ["a"], None)


def test_doctor_reports_invalid_agent_files(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    home = tmp_path / "home"
    (home / "agents").mkdir(parents=True)
    bad = home / "agents" / "broken.md"
    bad.write_text("no frontmatter\n", encoding="utf-8")
    config = replace(make_config(home), targets=())
    payload, code = cli.doctor_report(config)
    assert code == 1
    assert payload["agent_issues"] == [
        {"path": bad.as_posix(), "loc": "frontmatter", "message": "Agent file must start with a closed '---' YAML frontmatter block."}
    ]
    json.dumps(payload)


def _write_agent(runtime: Runtime, name: str, extra: str = "") -> None:
    (runtime.config.home / "agents" / f"{name}.md").write_text(
        f"---\nname: {name}\ndescription: Custom agent.\n{extra}---\nBody for {name}.\n", encoding="utf-8"
    )


def _admit_job(runtime: Runtime, project, agent: str) -> str:
    job_id = str(uuid.uuid4())
    runtime.admission.prepare(job_id, project.id, agent, "Do the task.")
    return job_id


def test_agent_routes_through_its_fallback_and_keeps_its_own_text(runtime: Runtime, project) -> None:
    _write_agent(runtime, "frontend", "fallback: worker-implement\n")

    job_id = _admit_job(runtime, project, "frontend")

    job = runtime.database.job(job_id)
    assert (job.agent, job.route_agent) == ("frontend", "worker-implement")
    plan = json.loads(runtime.database.job_record(job_id)["plan_json"])
    assert (plan["agent"], plan["route_agent"]) == ("frontend", "worker-implement")


def test_direct_profile_route_wins_over_the_fallback_at_submit(runtime: Runtime, project) -> None:
    _write_agent(runtime, "frontend", "fallback: worker-implement\n")
    selection = runtime.config.profiles["balanced"]["worker-implement"]
    current = runtime.catalogs.current
    runtime.catalogs.current = replace(
        current, profiles={"balanced": {**current.profiles["balanced"], "frontend": selection}}
    )

    job = runtime.database.job(_admit_job(runtime, project, "frontend"))

    assert job.route_agent == "frontend"


def test_agent_without_a_fallback_has_its_own_route_agent(runtime: Runtime, project) -> None:
    job = runtime.database.job(_admit_job(runtime, project, "code-review"))

    assert (job.agent, job.route_agent) == ("code-review", "code-review")


def test_unrouted_agent_with_a_fallback_names_both(runtime: Runtime, project) -> None:
    _write_agent(runtime, "other-custom")
    _write_agent(runtime, "frontend", "fallback: other-custom\n")

    error = _error(runtime, project, "frontend")

    assert error.code == "agent_unrouted"
    assert "'frontend'" in str(error) and "'other-custom'" in str(error)


def test_missing_fallback_agent_is_config_invalid_at_the_fallback_loc(runtime: Runtime, project) -> None:
    _write_agent(runtime, "frontend", "fallback: ghost\n")

    error = _error(runtime, project, "frontend")

    assert error.code == "config_invalid"
    assert "loc=fallback" in str(error)


def test_agent_file_with_a_self_fallback_is_config_invalid_at_the_fallback_loc(runtime: Runtime, project) -> None:
    _write_agent(runtime, "frontend", "fallback: frontend\n")

    error = _error(runtime, project, "frontend")

    assert error.code == "config_invalid"
    assert "loc=fallback" in str(error)


def test_profile_issue_is_config_invalid_with_its_loc(runtime: Runtime, project) -> None:
    from refract.config.inspection import make_issue

    issue = make_issue("unknown_target", ("profiles", "balanced", "adviser", "targets", 0))
    runtime.catalogs.current = replace(runtime.catalogs.current, profile_issues={("balanced", "adviser"): issue})

    error = _error(runtime, project, "adviser")

    assert error.code == "config_invalid"
    assert "loc=profiles.balanced.adviser.targets.0" in str(error)
    assert error.next_action == "Fix the config entry named in loc."
    _admit(runtime, project, "code-review")


def test_stored_plan_without_route_agent_reads_as_empty_route_for_the_job_view(runtime: Runtime, project) -> None:
    job_id = _admit_job(runtime, project, "code-review")
    record = dict(runtime.database.job_record(job_id))
    plan = json.loads(record["plan_json"])
    del plan["route_agent"]
    record["plan_json"] = json.dumps(plan)

    assert runtime.database.job_view(record).route_agent == ""


def _make_review_runtime(tmp_path: Path, targets):
    instance = Runtime(make_config(tmp_path / "home", targets=targets))
    root = tmp_path / "project"
    root.mkdir()
    project = register_project(instance, str(root))
    return instance, project


def _finish_job_with_attempts(
    runtime: Runtime,
    project,
    attempts: list[tuple[str, str, str]],
    *,
    agent: str = "worker-implement",
    final_state: str = "succeeded",
) -> str:
    """Admit a job and record attempts as (target_id, state, attempt_model_column)."""
    job_id = _admit_job(runtime, project, agent)
    if not attempts:
        runtime.database.finish_job(job_id, final_state)
        return job_id
    assert runtime.database.start_job(job_id)
    for index, (target_id, state, model_col) in enumerate(attempts):
        reason = "initial" if index == 0 else "fallback"
        attempt_id = runtime.database.begin_attempt(job_id, target_id, reason)
        assert attempt_id is not None
        if index < len(attempts) - 1:
            runtime.database.finish_attempt(
                attempt_id,
                state,
                failure_kind="transient" if state == "failed" else None,
                replay_safe=True,
                model=model_col,
            )
        else:
            runtime.database.finish_job(job_id, final_state, target=target_id, model=model_col)
    return job_id


def test_review_of_excludes_matching_backend_and_model_across_reasoning_and_keeps_others(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="impl-codex-low", backend="codex", model="gpt-5", reasoning="low"),
        TargetConfig(id="rev-codex-high", backend="codex", model="gpt-5", reasoning="high", env={"A": "1"}),
        TargetConfig(id="rev-codex-empty", backend="codex", model=""),
        TargetConfig(id="rev-pi-same-model", backend="pi", model="gpt-5"),
        TargetConfig(id="rev-claude", backend="claude", model="opus", env={"B": "2"}),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        impl_id = _finish_job_with_attempts(runtime, project, [("impl-codex-low", "succeeded", "")])
        review_id = str(uuid.uuid4())
        runtime.admission.prepare(review_id, project.id, "code-review", "Review changes.", review_of=[impl_id])

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["rev-codex-empty", "rev-pi-same-model", "rev-claude"]
        assert [item["id"] for item in plan["targets"]] == ["rev-codex-empty", "rev-pi-same-model", "rev-claude"]
        assert plan["environment_targets"] == ["rev-claude"]
        assert plan["review_of"] == [impl_id]
        assert plan["excluded_targets"] == ["impl-codex-low", "rev-codex-high"]
    finally:
        asyncio.run(runtime.close())


def test_review_of_empty_model_matches_only_empty_model_on_same_backend_using_plan_snapshot(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="codex-default-1", backend="codex", model=""),
        TargetConfig(id="codex-default-2", backend="codex", model="", reasoning="high"),
        TargetConfig(id="codex-explicit", backend="codex", model="gpt-5"),
        TargetConfig(id="claude-default", backend="claude", model=""),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        # Attempt row records runtime-reported model "gpt-5", but plan snapshot has model="".
        impl_id = _finish_job_with_attempts(runtime, project, [("codex-default-1", "succeeded", "gpt-5")])
        review_id = str(uuid.uuid4())
        runtime.admission.prepare(review_id, project.id, "code-review", "Review changes.", review_of=[impl_id])

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["codex-explicit", "claude-default"]
        assert plan["excluded_targets"] == ["codex-default-1", "codex-default-2"]
    finally:
        asyncio.run(runtime.close())


def test_review_of_counts_failed_attempts_and_combines_several_listed_jobs(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
        TargetConfig(id="t3", backend="pi", model="m3"),
        TargetConfig(id="t4", backend="agy", model="m4"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        impl_id = _finish_job_with_attempts(
            runtime, project, [("t1", "failed", ""), ("t2", "succeeded", "")]
        )
        fix_id = _finish_job_with_attempts(runtime, project, [("t3", "succeeded", "")])
        review_id = str(uuid.uuid4())
        runtime.admission.prepare(review_id, project.id, "code-review", "Review all.", review_of=[impl_id, fix_id])

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["t4"]
        assert plan["review_of"] == [impl_id, fix_id]
        assert plan["excluded_targets"] == ["t1", "t2", "t3"]
    finally:
        asyncio.run(runtime.close())


def test_review_of_all_targets_excluded_returns_agent_unrouted_without_value_error(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1", reasoning="low"),
        TargetConfig(id="t2", backend="codex", model="m1", reasoning="high"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        impl_id = _finish_job_with_attempts(runtime, project, [("t1", "succeeded", "")])
        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "code-review", "Review.", review_of=[impl_id])

        assert raised.value.code == "agent_unrouted"
        assert "review_of" in str(raised.value)
        assert "t1" in str(raised.value)
        assert "t2" in str(raised.value)
        assert len(runtime.database.jobs(project.id)) == 1
    finally:
        asyncio.run(runtime.close())


def test_review_of_remaining_targets_with_open_circuits_returns_targets_unavailable(tmp_path: Path) -> None:
    from refract.config import TargetConfig
    from refract.runner.planning import target_execution_key

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        impl_id = _finish_job_with_attempts(runtime, project, [("t1", "succeeded", "")])
        runtime.database.record_target_failure(target_execution_key(targets[1]), immediate=True, base_cooldown_s=9)

        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "code-review", "Review.", review_of=[impl_id])

        assert raised.value.code == "targets_unavailable"
        assert type(raised.value.retry_after_s) is int and raised.value.retry_after_s >= 1
    finally:
        asyncio.run(runtime.close())


def test_review_of_unknown_job_returns_unknown_job(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(
                str(uuid.uuid4()),
                project.id,
                "code-review",
                "Review.",
                review_of=["does-not-exist"],
            )
        assert raised.value.code == "unknown_job"
    finally:
        asyncio.run(runtime.close())


def test_review_of_accepts_terminal_job_from_another_project(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1", reasoning="low"),
        TargetConfig(id="t1-high", backend="codex", model="m1", reasoning="high"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        other_root = tmp_path / "other-project"
        other_root.mkdir()
        other_project = register_project(runtime, str(other_root))
        other_job = _finish_job_with_attempts(runtime, other_project, [("t1", "succeeded", "")])

        review_id = str(uuid.uuid4())
        runtime.admission.prepare(
            review_id,
            project.id,
            "code-review",
            "Review.",
            review_of=[other_job],
        )

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["t2"]
        assert [item["id"] for item in plan["targets"]] == ["t2"]
        assert plan["review_of"] == [other_job]
        assert plan["excluded_targets"] == ["t1", "t1-high"]
    finally:
        asyncio.run(runtime.close())


@pytest.mark.parametrize("state", ["queued", "running"])
def test_review_of_non_terminal_job_returns_invalid_state(tmp_path: Path, state: str) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        active_id = _admit_job(runtime, project, "worker-implement")
        if state == "running":
            assert runtime.database.start_job(active_id)

        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "code-review", "Review.", review_of=[active_id])
        assert raised.value.code == "invalid_state"
    finally:
        asyncio.run(runtime.close())


def test_review_of_job_without_attempts_excludes_nothing(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        cancelled_id = _finish_job_with_attempts(runtime, project, [], final_state="cancelled")
        review_id = str(uuid.uuid4())
        runtime.admission.prepare(review_id, project.id, "code-review", "Review.", review_of=[cancelled_id])

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["t1", "t2"]
        assert plan["review_of"] == [cancelled_id]
        assert plan["excluded_targets"] == []
    finally:
        asyncio.run(runtime.close())


def test_review_of_attempt_target_missing_from_plan_json_returns_config_invalid(tmp_path: Path) -> None:
    from refract.config import TargetConfig

    targets = (
        TargetConfig(id="t1", backend="codex", model="m1"),
        TargetConfig(id="t2", backend="claude", model="m2"),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        corrupt_id = _finish_job_with_attempts(runtime, project, [("t1", "succeeded", "")])
        stored = json.loads(runtime.database.job_record(corrupt_id)["plan_json"])
        stored["targets"] = [item for item in stored["targets"] if item["id"] != "t1"]
        runtime.database._connection.execute(
            "UPDATE jobs SET plan_json=? WHERE id=?", (json.dumps(stored), corrupt_id)
        )
        runtime.database._connection.commit()

        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "code-review", "Review.", review_of=[corrupt_id])
        assert raised.value.code == "config_invalid"
    finally:
        asyncio.run(runtime.close())
