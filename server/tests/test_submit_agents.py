"""Submission checks for agent names and review exclusions."""

from __future__ import annotations

import asyncio
import json
import uuid
from dataclasses import replace
from pathlib import Path

import pytest

from refract.models import OrchestrationError
from refract.runtime import Runtime
from tests.orchestration_helpers import config as make_config
from tests.orchestration_helpers import register_project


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


def _admit_job(runtime: Runtime, project, agent: str) -> str:
    job_id = str(uuid.uuid4())
    runtime.admission.prepare(job_id, project.id, agent, "Do the task.")
    return job_id


def test_submit_accepts_an_agent_that_the_profile_maps(runtime: Runtime, project) -> None:
    _admit(runtime, project, "review")


def test_runtime_start_creates_no_agent_or_rule_directory(runtime: Runtime) -> None:
    assert not (runtime.config.home / "agents").exists()
    assert not (runtime.config.home / "rules").exists()


def test_unrouted_agent_has_its_code_and_next_action(runtime: Runtime, project) -> None:
    error = _error(runtime, project, "custom")
    assert error.code == "agent_unrouted"
    assert "does not map agent 'custom'" in str(error)
    assert error.next_action == "Choose another profile, or add the agent to the profile."


def test_profile_issue_is_config_invalid_with_its_loc(runtime: Runtime, project) -> None:
    from refract.config.inspection import make_issue

    issue = make_issue("unknown_target", ("profiles", "balanced", "advise", "targets", 0))
    runtime.catalogs.current = replace(runtime.catalogs.current, profile_issues={("balanced", "advise"): issue})

    error = _error(runtime, project, "advise")

    assert error.code == "config_invalid"
    assert "loc=profiles.balanced.advise.targets.0" in str(error)
    assert error.next_action == "Fix the config entry named in loc."
    _admit(runtime, project, "review")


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
    agent: str = "worker",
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
        TargetConfig(id="worker-codex-low", backend="codex", model="gpt-5", reasoning="low"),
        TargetConfig(id="rev-codex-high", backend="codex", model="gpt-5", reasoning="high", env={"A": "1"}),
        TargetConfig(id="rev-codex-empty", backend="codex", model=""),
        TargetConfig(id="rev-pi-same-model", backend="pi", model="gpt-5"),
        TargetConfig(id="rev-claude", backend="claude", model="opus", env={"B": "2"}),
    )
    runtime, project = _make_review_runtime(tmp_path, targets)
    try:
        impl_id = _finish_job_with_attempts(runtime, project, [("worker-codex-low", "succeeded", "")])
        review_id = str(uuid.uuid4())
        runtime.admission.prepare(review_id, project.id, "review", "Review changes.", review_of=[impl_id])

        plan = json.loads(runtime.database.job_record(review_id)["plan_json"])
        assert plan["selection"]["targets"] == ["rev-codex-empty", "rev-pi-same-model", "rev-claude"]
        assert [item["id"] for item in plan["targets"]] == ["rev-codex-empty", "rev-pi-same-model", "rev-claude"]
        assert plan["environment_targets"] == ["rev-claude"]
        assert plan["review_of"] == [impl_id]
        assert plan["excluded_targets"] == ["worker-codex-low", "rev-codex-high"]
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
        runtime.admission.prepare(review_id, project.id, "review", "Review changes.", review_of=[impl_id])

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
        runtime.admission.prepare(review_id, project.id, "review", "Review all.", review_of=[impl_id, fix_id])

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
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "review", "Review.", review_of=[impl_id])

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
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "review", "Review.", review_of=[impl_id])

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
                "review",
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
            "review",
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
        active_id = _admit_job(runtime, project, "worker")
        if state == "running":
            assert runtime.database.start_job(active_id)

        with pytest.raises(OrchestrationError) as raised:
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "review", "Review.", review_of=[active_id])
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
        runtime.admission.prepare(review_id, project.id, "review", "Review.", review_of=[cancelled_id])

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
            runtime.admission.prepare(str(uuid.uuid4()), project.id, "review", "Review.", review_of=[corrupt_id])
        assert raised.value.code == "config_invalid"
    finally:
        asyncio.run(runtime.close())
