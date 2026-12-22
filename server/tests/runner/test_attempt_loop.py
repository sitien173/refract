"""One test per row of the DESIGN.md attempt table, plus the loop invariants."""

from __future__ import annotations

import asyncio
import threading
from dataclasses import replace

import pytest

from refract.config import RetryPolicy, TargetSelection
from refract.runner import routing
from refract.runner.drivers import DriverResult
from refract.runner.planning import target_execution_key
from refract.runner.replay import RESUME_PROMPT
from tests.runner.support import (
    FATAL,
    OK,
    OVERFLOW,
    TRANSIENT,
    ScriptedDrivers,
    Step,
    open_circuit,
    run_job,
    target,
)

RETRY = RetryPolicy(2, ("rate_limit",), ())
_REAL_READ_PROVIDER = routing.read_provider
_AGENTS = ("worker", "review", "advise", "general")
_FULL = {
    "id": "codex", "label": "Codex", "status": "ok", "stale": False, "fetched_at": None, "hint": "",
    "windows": [{"id": "5h", "label": "5h", "used_percent": 99, "window_minutes": 300, "resets_at": None}],
}
_DISABLED = {"id": "x", "label": "X", "status": "disabled", "stale": False, "fetched_at": None, "hint": "", "windows": []}


async def _run(tmp_path, drivers, targets, **kwargs):
    runtime, job, rows = await run_job(tmp_path, drivers, targets, **kwargs)
    return runtime, job, rows


@pytest.mark.asyncio
async def test_row1_success_finishes_with_one_initial_attempt(tmp_path) -> None:
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(OK), (target("a"),))
    try:
        assert job.state == "succeeded"
        assert rows == [("initial", "a", "succeeded", None, 1)]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row2_retry_codes_match_runs_same_target_again(tmp_path) -> None:
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(TRANSIENT, OK), (target("a", retry=RETRY),))
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1], r[2]) for r in rows] == [("initial", "a", "failed"), ("retry", "a", "succeeded")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row2_retry_stops_when_attempts_are_exhausted(tmp_path) -> None:
    drivers = ScriptedDrivers(TRANSIENT, TRANSIENT, TRANSIENT, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", retry=RETRY),))
    try:
        assert job.state == "failed"
        assert [r[0] for r in rows] == ["initial", "retry", "retry"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row2_empty_retry_policy_matches_nothing(tmp_path) -> None:
    runtime, _job, rows = await _run(
        tmp_path, ScriptedDrivers(TRANSIENT, OK), (target("a", retry=RetryPolicy(2, (), ())), target("b")),
    )
    try:
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fallback", "b")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row3_context_overflow_starts_fresh_session(tmp_path) -> None:
    def prepare(runtime, project):
        from refract.runner.planning import target_execution_key
        runtime.database.store_session(
            project_id=project.id, session="s", agent="worker",
            target_key=target_execution_key(runtime.config.targets[0]), backend_session_id="old",
        )

    drivers = ScriptedDrivers(OVERFLOW, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a"),), prepare=prepare, session="s")
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[3]) for r in rows] == [("initial", "context_overflow"), ("fresh_session", None)]
        assert drivers.calls == [("a", "old"), ("a", "")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row3_at_most_one_fresh_session_per_job(tmp_path) -> None:
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(OVERFLOW, OVERFLOW, OK), (target("a"), target("b")))
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fresh_session", "a")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row4_transient_falls_back_to_next_target(tmp_path) -> None:
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(TRANSIENT, OK), (target("a"), target("b")))
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1], r[2]) for r in rows] == [("initial", "a", "failed"), ("fallback", "b", "succeeded")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row4_target_fatal_falls_back_to_next_target(tmp_path) -> None:
    runtime, _job, rows = await _run(tmp_path, ScriptedDrivers(FATAL, OK), (target("a"), target("b")))
    try:
        assert [(r[0], r[1], r[3]) for r in rows] == [("initial", "a", "target_fatal"), ("fallback", "b", None)]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row4_fallback_skips_open_circuit_target(tmp_path) -> None:
    a, b, c = target("a"), target("b"), target("c")
    drivers = ScriptedDrivers(TRANSIENT, OK)
    runtime, _job, rows = await run_job(tmp_path, drivers, (a, b, c), prepare=lambda rt, _p: open_circuit(rt, b))
    try:
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fallback", "c")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row4_never_revisits_a_failed_target(tmp_path) -> None:
    runtime, job, rows = await _run(
        tmp_path, ScriptedDrivers(TRANSIENT, TRANSIENT, TRANSIENT, OK), (target("a"), target("b")),
    )
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fallback", "b")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_fresh_session_then_fallback_on_the_same_job(tmp_path) -> None:
    runtime, job, rows = await _run(
        tmp_path, ScriptedDrivers(OVERFLOW, TRANSIENT, OK), (target("a"), target("b")),
    )
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fresh_session", "a"), ("fallback", "b")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row5_failure_with_no_recovery_reports_next_target(tmp_path) -> None:
    a, b = target("a"), target("b")
    drivers = ScriptedDrivers(Step(TRANSIENT, tool=True))
    runtime, job, rows = await _run(tmp_path, drivers, (a, b))
    try:
        assert job.state == "failed"
        assert job.result.failure_kind == "transient"
        assert len(rows) == 1
        assert runtime.live_routing(job)["retry"]["next_target"] == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row5_no_next_target_when_none_remains(tmp_path) -> None:
    runtime, job, _rows = await _run(tmp_path, ScriptedDrivers(Step(TRANSIENT, tool=True)), (target("a"),))
    try:
        assert job.state == "failed"
        assert runtime.live_routing(job)["retry"]["next_target"] is None
    finally:
        await runtime.close()


def _make_b_sticky(runtime, project) -> None:
    from refract.store import sessions
    with runtime.database._connection:
        sessions.set_sticky_target(runtime.database._connection, project.id, "s", "worker", "b")


@pytest.mark.asyncio
async def test_row5_next_target_follows_the_sticky_routing_order(tmp_path) -> None:
    drivers = ScriptedDrivers(Step(TRANSIENT, tool=True))
    runtime, job, rows = await _run(
        tmp_path, drivers, (target("a"), target("b")), prepare=_make_b_sticky, session="s",
    )
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "b")]
        assert job.result.next_target == "a"
        assert runtime.live_routing(job)["retry"]["next_target"] == "a"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_row5_reported_next_target_ignores_a_config_change_after_submission(tmp_path) -> None:
    from dataclasses import replace

    from refract.config import TargetSelection

    runtime, job, _rows = await _run(
        tmp_path, ScriptedDrivers(Step(TRANSIENT, tool=True)), (target("a"), target("b")),
    )
    try:
        assert runtime.live_routing(job)["retry"]["next_target"] == "b"
        reordered = TargetSelection(("b", "a"))
        runtime.catalogs.current = replace(runtime.catalogs.current, profiles={"balanced": {
            name: reordered for name in ("worker", "review", "advise", "general")}})
        again = runtime.database.job(job.id)
        assert runtime.live_routing(again)["retry"]["next_target"] == "b"
        assert again.result.next_target == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_each_attempt_releases_target_capacity_before_the_next(tmp_path) -> None:
    class Probe(ScriptedDrivers):
        active: list[int]

        async def execute(self, *, target, **kwargs):
            self.active.append(self.runtime.target_executor._target_active.get(target.id, 0))
            return await super().execute(target=target, **kwargs)

    drivers = Probe(TRANSIENT, OK)
    drivers.active = []
    runtime, job, _rows = await _run(tmp_path, drivers, (target("a", retry=RETRY),))
    try:
        assert job.state == "succeeded"
        assert drivers.active == [1, 1]
        assert runtime.target_executor._target_active == {}
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_reasoning_override_reaches_every_attempt_through_retry_fresh_session_and_fallback(
    tmp_path,
) -> None:
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.planning import target_execution_key
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    class ReasoningProbe(ScriptedDrivers):
        def __init__(self, *steps) -> None:
            super().__init__(*steps)
            self.seen: list[tuple[str, str | None]] = []

        async def execute(self, *, target, **kwargs):
            self.seen.append((target.id, kwargs.get("reasoning")))
            return await super().execute(target=target, **kwargs)

    a = TargetConfig(id="a", backend="claude", reasoning="low", retry=RetryPolicy(1, ("rate_limit",), ()))
    b = TargetConfig(id="b", backend="codex", reasoning="medium")
    selection = TargetSelection(("a", "b"), reasoning="max")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(a, b),
        profiles={"balanced": {name: selection for name in ("worker", "review", "advise", "general")}},
    )
    drivers = ReasoningProbe(TRANSIENT, OVERFLOW, TRANSIENT, OK)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        sub = await runtime.submit(project.id, "worker", "prompt")
        job = await runtime.wait(sub.job_id, 10)
        assert job.state == "succeeded"
        assert drivers.seen == [("a", "max"), ("a", "max"), ("a", "max"), ("b", "max")]
        assert getattr(job, "reasoning", None) == "max"
        attempts = runtime.database.job_attempts(job.id)
        assert [(row["reason"], row["target"], row.get("reasoning")) for row in attempts] == [
            ("initial", "a", "max"),
            ("retry", "a", "max"),
            ("fresh_session", "a", "max"),
            ("fallback", "b", "max"),
        ]
        # Circuit / session key depends only on TargetConfig, never on the selection override.
        plan_targets = runtime.database.job_record(job.id)["plan_json"]
        assert '"reasoning": "low"' in plan_targets
        assert target_execution_key(a) == target_execution_key(TargetConfig(id="a", backend="claude", reasoning="low", retry=RETRY))
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_attempt_records_target_reasoning_without_override_and_empty_for_unleveled_agy(
    tmp_path,
) -> None:
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.agy_catalog import reset_cache
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    class ReasoningProbe(ScriptedDrivers):
        def __init__(self, *steps) -> None:
            super().__init__(*steps)
            self.seen: list[tuple[str, str, str | None]] = []

        async def execute(self, *, target, **kwargs):
            self.seen.append((target.id, target.model, kwargs.get("reasoning")))
            return await super().execute(target=target, **kwargs)

    catalog_calls = 0

    def fail_if_called(_timeout_s: float) -> str:
        nonlocal catalog_calls
        catalog_calls += 1
        raise AssertionError("agy catalog must not be read when agy has no effective level")

    reset_cache(runner=fail_if_called)
    claude_target = TargetConfig(id="c1", backend="claude", reasoning="medium")
    agy_target = TargetConfig(id="a1", backend="agy", model="Gemini 4 Argon (High)", reasoning="")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(claude_target, agy_target),
        profiles={
            "balanced": {"worker": TargetSelection(("c1",)), "advise": TargetSelection(("a1",))},
        },
    )
    drivers = ReasoningProbe(OK, OK)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        claude_sub = await runtime.submit(project.id, "worker", "prompt")
        claude_job = await runtime.wait(claude_sub.job_id, 10)
        claude_attempts = runtime.database.job_attempts(claude_job.id)
        assert [row.get("reasoning") for row in claude_attempts] == ["medium"]
        assert claude_job.reasoning == ""

        agy_sub = await runtime.submit(project.id, "advise", "prompt")
        agy_job = await runtime.wait(agy_sub.job_id, 10)
        agy_attempts = runtime.database.job_attempts(agy_job.id)
        assert [row.get("reasoning") for row in agy_attempts] == [""]
        assert agy_job.reasoning == ""
        assert catalog_calls == 0
        assert drivers.seen[0] == ("c1", "", "medium")
        assert drivers.seen[1] == ("a1", "Gemini 4 Argon (High)", None)
    finally:
        reset_cache()
        await runtime.close()


_AGY_TEST_CATALOG = (
    "Fetching available models...\r\n"
    "gemini-4-argon-high\tGemini 4 Argon (High)\r\n"
    "gemini-4-argon-medium\tGemini 4 Argon (Medium)\r\n"
    "gemini-4-carbon-low\tGemini 4 Carbon (Low)\r\n"
    "gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\r\n"
    "gemini-4-carbon-high\tGemini 4 Carbon (High)\r\n"
    "gemini-4-neon-low\tGemini 4 Neon (Low)\r\n"
    "gemini-pro-orchestrator-neon\tOrchestrator (Neon)\r\n"
    "gemini-pro-orchestrator\tOrchestrator (Carbon)\r\n"
)


@pytest.mark.asyncio
async def test_agy_rewrite_keeps_keys_records_level_and_variant_fallback(tmp_path) -> None:
    import json
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.agy_catalog import reset_cache
    from refract.runner.drivers import DriverResult
    from refract.runner.planning import target_execution_key
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    class AgyModelProbe(ScriptedDrivers):
        def __init__(self, *steps) -> None:
            super().__init__(*steps)
            self.seen: list[tuple[str, str, str | None]] = []

        async def execute(self, *, target, **kwargs):
            self.seen.append((target.id, target.model, kwargs.get("reasoning")))
            return await super().execute(target=target, **kwargs)

    reset_cache(runner=lambda _t: _AGY_TEST_CATALOG)
    argon = TargetConfig(id="agy-argon", backend="agy", model="Gemini 4 Argon (High)")
    carbon = TargetConfig(id="agy-carbon", backend="agy", model="Gemini 4 Carbon", reasoning="high")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(argon, carbon),
        profiles={
            "balanced": {
                "worker": TargetSelection(("agy-argon",)),
                "advise": TargetSelection(("agy-carbon",)),
            },
        },
    )
    ok_no_model = Step(DriverResult("SUCCESS", "sess-1", "done", "", "", model=None))
    drivers = AgyModelProbe(ok_no_model, ok_no_model)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))

        # Submit override rewrites level display name while preserving execution/session keys.
        sub1 = await runtime.submit(project.id, "worker", "prompt", reasoning="medium")
        job1 = await runtime.wait(sub1.job_id, 10)
        assert job1.state == "succeeded"
        assert job1.reasoning == "medium"
        assert drivers.seen[0] == ("agy-argon", "Gemini 4 Argon (Medium)", None)
        attempts1 = runtime.database.job_attempts(job1.id)
        assert [(a["reasoning"], a["model"]) for a in attempts1] == [("medium", "Gemini 4 Argon (Medium)")]
        raw_plan1 = json.loads(runtime.database.job_record(job1.id)["plan_json"])
        assert raw_plan1["targets"][0]["model"] == "Gemini 4 Argon (High)"
        assert raw_plan1["model_overrides"] == {"agy-argon": "Gemini 4 Argon (Medium)"}
        assert runtime.database.session(
            project.id, "worker", "worker", target_execution_key(argon)
        ) == "sess-1"
        assert runtime.database.session(
            project.id,
            "worker",
            "worker",
            target_execution_key(replace(argon, model="Gemini 4 Argon (Medium)")),
        ) == ""

        # target.reasoning on agy rewrites base display name without submit/profile override.
        sub2 = await runtime.submit(project.id, "advise", "prompt")
        job2 = await runtime.wait(sub2.job_id, 10)
        assert job2.state == "succeeded"
        assert job2.reasoning == ""
        assert drivers.seen[1] == ("agy-carbon", "Gemini 4 Carbon (High)", None)
        attempts2 = runtime.database.job_attempts(job2.id)
        assert [(a["reasoning"], a["model"]) for a in attempts2] == [("high", "Gemini 4 Carbon (High)")]
        raw_plan2 = json.loads(runtime.database.job_record(job2.id)["plan_json"])
        assert raw_plan2["targets"][0]["model"] == "Gemini 4 Carbon"
        assert raw_plan2["model_overrides"] == {"agy-carbon": "Gemini 4 Carbon (High)"}
    finally:
        reset_cache()
        await runtime.close()


@pytest.mark.asyncio
async def test_agy_invalid_model_selection_clears_cache_without_changing_classification(
    tmp_path,
) -> None:
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.agy_catalog import get_cached_catalog, reset_cache
    from refract.runner.drivers import DriverResult
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    calls = 0

    def runner(_timeout_s: float) -> str:
        nonlocal calls
        calls += 1
        return _AGY_TEST_CATALOG

    reset_cache(runner=runner)
    agy_target = TargetConfig(id="agy-carbon", backend="agy", model="Gemini 4 Carbon")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(agy_target,),
        profiles={"balanced": {"worker": TargetSelection(("agy-carbon",))}},
    )
    stale_err = Step(
        DriverResult(
            "TARGET_FATAL",
            "",
            "",
            "invalid model selection (Gemini 4 Carbon (Low)): model removed",
            "invalid_model",
        )
    )
    drivers = ScriptedDrivers(TRANSIENT, stale_err)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))

        # Unrelated transient failure leaves the catalog cache intact.
        sub_ok_cache = await runtime.submit(project.id, "worker", "first", reasoning="low")
        job_transient = await runtime.wait(sub_ok_cache.job_id, 10)
        assert job_transient.state == "failed"
        assert calls == 1
        assert get_cached_catalog() is not None

        # invalid model selection clears cache while preserving TARGET_FATAL -> target_fatal.
        sub_stale = await runtime.submit(project.id, "worker", "second", reasoning="low")
        job_stale = await runtime.wait(sub_stale.job_id, 10)
        assert job_stale.state == "failed"
        assert job_stale.result.failure_kind == "target_fatal"
        assert calls == 1
        assert get_cached_catalog() is None
    finally:
        reset_cache()
        await runtime.close()


@pytest.mark.asyncio
async def test_agy_catalog_read_does_not_hold_admission_lock(tmp_path) -> None:
    import threading
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.agy_catalog import reset_cache
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    lock_free_during_fetch = False
    agy_target = TargetConfig(id="agy-carbon", backend="agy", model="Gemini 4 Carbon")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(agy_target,),
        profiles={"balanced": {"worker": TargetSelection(("agy-carbon",))}},
    )
    runtime = Runtime(catalog)
    drivers = ScriptedDrivers(OK)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime

    def probe_lock_runner(_timeout_s: float) -> str:
        nonlocal lock_free_during_fetch
        acquired: list[bool] = []

        def check_from_other_thread() -> None:
            got = runtime.admission.lock.acquire(blocking=False)
            acquired.append(got)
            if got:
                runtime.admission.lock.release()

        thread = threading.Thread(target=check_from_other_thread)
        thread.start()
        thread.join(timeout=5)
        lock_free_during_fetch = acquired == [True]
        return _AGY_TEST_CATALOG

    reset_cache(runner=probe_lock_runner)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        sub = await runtime.submit(project.id, "worker", "prompt", reasoning="medium")
        job = await runtime.wait(sub.job_id, 10)
        assert job.state == "succeeded"
        assert lock_free_during_fetch is True
    finally:
        reset_cache()
        await runtime.close()


@pytest.mark.asyncio
async def test_review_of_matches_agy_base_model_names_and_stored_variants(tmp_path) -> None:
    import json
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runner.agy_catalog import reset_cache
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    reset_cache(runner=lambda _t: _AGY_TEST_CATALOG)
    targets = (
        TargetConfig(id="agy-argon-base", backend="agy", model="Gemini 4 Argon"),
        TargetConfig(id="agy-argon-med", backend="agy", model="Gemini 4 Argon (Medium)"),
        TargetConfig(id="agy-carbon-id", backend="agy", model="gemini-4-carbon"),
        TargetConfig(id="agy-carbon-id-low", backend="agy", model="gemini-4-carbon-low"),
        TargetConfig(id="agy-orch-neon", backend="agy", model="Orchestrator (Neon)"),
        TargetConfig(id="agy-orch-carbon", backend="agy", model="Orchestrator (Carbon)"),
        TargetConfig(id="codex-high", backend="codex", model="gpt-5-high"),
        TargetConfig(id="codex-low", backend="codex", model="gpt-5-low"),
    )
    catalog = replace(
        config(tmp_path / "home"),
        targets=targets,
        profiles={
            "argon": {
                "worker": TargetSelection(("agy-argon-base",)),
                "review": TargetSelection(("agy-argon-med", "agy-carbon-id-low")),
            },
            "carbon-id": {
                "worker": TargetSelection(("agy-carbon-id",)),
                "review": TargetSelection(("agy-carbon-id-low", "agy-orch-carbon")),
            },
            "orch": {
                "worker": TargetSelection(("agy-orch-neon",)),
                "review": TargetSelection(("agy-orch-neon", "agy-orch-carbon")),
            },
            "codex": {
                "worker": TargetSelection(("codex-high",)),
                "review": TargetSelection(("codex-high", "codex-low")),
            },
        },
    )
    drivers = ScriptedDrivers(OK, OK, OK, OK, OK, OK, OK, OK)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))

        # Display name variant in model_overrides excludes same-base agy (Medium).
        impl_argon = await runtime.submit(
            project.id, "worker", "worker", profile="argon", reasoning="high"
        )
        await runtime.wait(impl_argon.job_id, 10)
        rev_argon = await runtime.submit(
            project.id, "review", "rev", profile="argon", review_of=[impl_argon.job_id]
        )
        rev_argon_job = await runtime.wait(rev_argon.job_id, 10)
        assert rev_argon_job.target_id == "agy-carbon-id-low"
        rev_plan = json.loads(runtime.database.job_record(rev_argon.job_id)["plan_json"])
        assert rev_plan["excluded_targets"] == ["agy-argon-med"]

        # ID form variant in model_overrides excludes same-base agy id-low.
        impl_carbon = await runtime.submit(
            project.id, "worker", "worker", profile="carbon-id", reasoning="high"
        )
        await runtime.wait(impl_carbon.job_id, 10)
        rev_carbon = await runtime.submit(
            project.id, "review", "rev", profile="carbon-id", review_of=[impl_carbon.job_id]
        )
        rev_carbon_job = await runtime.wait(rev_carbon.job_id, 10)
        assert rev_carbon_job.target_id == "agy-orch-carbon"

        # Non-level parentheses like Orchestrator (Neon) vs Orchestrator (Carbon) stay distinct.
        impl_orch = await runtime.submit(project.id, "worker", "worker", profile="orch")
        await runtime.wait(impl_orch.job_id, 10)
        rev_orch = await runtime.submit(
            project.id, "review", "rev", profile="orch", review_of=[impl_orch.job_id]
        )
        rev_orch_job = await runtime.wait(rev_orch.job_id, 10)
        assert rev_orch_job.target_id == "agy-orch-carbon"

        # Non-agy keeps exact matching (gpt-5-high does not exclude gpt-5-low).
        impl_codex = await runtime.submit(project.id, "worker", "worker", profile="codex")
        await runtime.wait(impl_codex.job_id, 10)
        rev_codex = await runtime.submit(
            project.id, "review", "rev", profile="codex", review_of=[impl_codex.job_id]
        )
        rev_codex_job = await runtime.wait(rev_codex.job_id, 10)
        assert rev_codex_job.target_id == "codex-low"
    finally:
        reset_cache()
        await runtime.close()


@pytest.mark.asyncio
async def test_from_job_copies_legacy_plan_without_selection_reasoning_and_allows_empty_string_override(
    tmp_path,
) -> None:
    import json
    from dataclasses import replace

    from refract.config import TargetConfig, TargetSelection
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    target_a = TargetConfig(id="a", backend="claude", reasoning="low")
    catalog = replace(
        config(tmp_path / "home"),
        targets=(target_a,),
        profiles={
            "balanced": {
                "worker": TargetSelection(("a",), reasoning="high"),
            },
        },
    )
    drivers = ScriptedDrivers(OK, OK, OK)
    runtime = Runtime(catalog)
    runtime.drivers = drivers
    drivers.database = runtime.database
    drivers.runtime = runtime
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        first = await runtime.submit(project.id, "worker", "prompt")
        first_job = await runtime.wait(first.job_id, 10)
        assert first_job.state == "succeeded"

        # Simulate a legacy pre-Phase-1 plan without `selection.reasoning`.
        raw_plan = json.loads(runtime.database.job_record(first_job.id)["plan_json"])
        raw_plan["selection"].pop("reasoning", None)
        with runtime.database._connection:
            runtime.database._connection.execute(
                "UPDATE jobs SET plan_json=? WHERE id=?",
                (json.dumps(raw_plan), first_job.id),
            )

        copied = await runtime.submit_from_job(first_job.id, project_id=project.id, target="a")
        copied_job = await runtime.wait(copied.job_id, 10)
        assert copied_job.state == "succeeded"
        assert [row.get("reasoning") for row in runtime.database.job_attempts(copied_job.id)] == ["low"]
        assert copied_job.reasoning == ""

        # Explicit reasoning="" replaces a non-empty source override with no override.
        second = await runtime.submit(project.id, "worker", "prompt")
        second_job = await runtime.wait(second.job_id, 10)
        assert second_job.reasoning == "high"
        cleared = await runtime.submit_from_job(second_job.id, project_id=project.id, target="a", reasoning="")
        cleared_job = await runtime.wait(cleared.job_id, 10)
        assert cleared_job.reasoning == ""
        assert [row.get("reasoning") for row in runtime.database.job_attempts(cleared_job.id)] == ["low"]
    finally:
        await runtime.close()


def _gate_codex(monkeypatch) -> None:
    """Give the Router a full `codex` reading and no reading for any other provider."""
    monkeypatch.setattr(
        routing, "read_provider", lambda _reader, provider: _FULL if provider == "codex" else _DISABLED,
    )


def _prepare(strategy: str = "quota-first", *, sticky: bool = False):
    def prepare(runtime, project) -> None:
        selection = TargetSelection(tuple(tgt.id for tgt in runtime.config.targets), strategy=strategy)
        runtime.catalogs.current = replace(
            runtime.catalogs.current, profiles={"balanced": {name: selection for name in _AGENTS}},
        )
        if sticky:
            _make_b_sticky(runtime, project)

    return prepare


def _attempts(runtime, job) -> list[tuple[str, str]]:
    return [(row["reason"], row["target"]) for row in runtime.database.job_attempts(job.id)]


@pytest.mark.asyncio
async def test_a_gated_provider_starts_the_job_on_the_next_target(tmp_path, monkeypatch) -> None:
    _gate_codex(monkeypatch)
    runtime, job, rows = await _run(
        tmp_path, ScriptedDrivers(OK), (target("a", backend="codex"), target("b")),
    )
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1]) for r in rows] == [("initial", "b")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_fallback_follows_the_gated_routing_order(tmp_path, monkeypatch) -> None:
    _gate_codex(monkeypatch)
    targets = (target("a", backend="codex"), target("b"), target("c"))
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(TRANSIENT, OK), targets)
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1]) for r in rows] == [("initial", "b"), ("fallback", "c")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_next_target_follows_the_gated_routing_order(tmp_path, monkeypatch) -> None:
    _gate_codex(monkeypatch)
    targets = (target("a", backend="codex"), target("b"), target("c"))
    drivers = ScriptedDrivers(Step(TRANSIENT, tool=True))
    runtime, job, rows = await _run(tmp_path, drivers, targets)
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "b")]
        assert job.result.next_target == "c"
        assert runtime.live_routing(job)["retry"]["next_target"] == "c"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_round_robin_rotates_the_start_and_the_fallback_across_jobs_and_a_config_refresh(tmp_path) -> None:
    drivers = ScriptedDrivers(TRANSIENT, OK, TRANSIENT, OK)
    runtime, first, _rows = await _run(
        tmp_path, drivers, (target("a"), target("b"), target("c")), prepare=_prepare("round-robin"),
    )
    try:
        assert _attempts(runtime, first) == [("initial", "a"), ("fallback", "b")]
        runtime.target_executor.refresh_configuration(runtime.catalogs.current)
        second = await runtime.wait((await runtime.submit(first.project_id, "worker", "again", fresh=True)).job_id, 10)
        assert _attempts(runtime, second) == [("initial", "b"), ("fallback", "c")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_round_robin_job_with_a_sticky_target_falls_back_in_sticky_first_order(tmp_path) -> None:
    runtime, job, rows = await _run(
        tmp_path, ScriptedDrivers(TRANSIENT, OK), (target("a"), target("b"), target("c")),
        prepare=_prepare("round-robin", sticky=True), session="s",
    )
    try:
        assert [(r[0], r[1]) for r in rows] == [("initial", "b"), ("fallback", "a")]
        assert job.state == "succeeded"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_runtime_gates_with_its_quota_monitor(tmp_path, monkeypatch) -> None:
    from refract.quotas import QuotaMonitor

    monkeypatch.setattr(routing, "read_provider", _REAL_READ_PROVIDER)
    monkeypatch.setattr(
        QuotaMonitor, "read", lambda _self, provider, *, force=False: _FULL if provider == "codex" else _DISABLED,
    )
    runtime, _job, rows = await _run(
        tmp_path, ScriptedDrivers(OK), (target("a", backend="codex"), target("b")),
    )
    try:
        assert [(r[0], r[1]) for r in rows] == [("initial", "b")]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_cancel_while_the_quota_is_read_returns_the_cancelled_result_before_any_attempt(
    tmp_path, monkeypatch,
) -> None:
    from refract.config import TargetConfig
    from refract.runner.attempts import TargetExecutor
    from refract.runner.planning import resolve_execution_plan
    from refract.scheduling.cancel import CancelEvent
    from refract.store.database import Database
    from tests.orchestration_helpers import FakeDrivers, config, repository

    started, release = threading.Event(), threading.Event()

    def blocking_read(_reader, _provider):
        started.set()
        release.wait(5)
        return _DISABLED

    monkeypatch.setattr(routing, "read_provider", blocking_read)
    targets = (TargetConfig(id="a", backend="codex"), TargetConfig(id="b", backend="claude"))
    catalog = config(tmp_path / "home", targets)
    database = Database(catalog.database_path)
    executor = TargetExecutor(catalog, database, FakeDrivers(), quota_reader=lambda _provider: _DISABLED)
    project = database.upsert_project(project_id="p1", root=repository(tmp_path).as_posix())
    plan = resolve_execution_plan("worker", catalog, "balanced")
    cancel_event = CancelEvent()
    job = asyncio.create_task(executor.execute(
        job_id="j1", project=project, agent="worker", session="s", plan=plan, prompt="x",
        cwd=tmp_path, cancel_event=cancel_event,
    ))
    try:
        assert await asyncio.to_thread(started.wait, 2), "the quota read never started"
        cancel_event.set()
        result = await asyncio.wait_for(job, 2)
        assert result.result.outcome == "CANCELLED"
        assert database.job_attempts("j1") == []
    finally:
        release.set()
        await asyncio.sleep(0.05)
        database.close()


RESUMABLE = DriverResult("RETRYABLE", "sid-1", "", "temporary", "rate_limit")
_TOOL_THEN_FAIL = Step(RESUMABLE, tool=True)


@pytest.mark.asyncio
@pytest.mark.parametrize("backend", ["claude", "codex", "pi", "agy"])
async def test_resume_runs_one_attempt_on_the_same_target_with_the_failed_session_and_the_fixed_prompt(
    tmp_path, backend: str,
) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", backend=backend), target("b", backend=backend)))
    try:
        assert job.state == "succeeded"
        assert drivers.calls[1] == ("a", "sid-1")
        assert drivers.prompts[0] != RESUME_PROMPT
        assert drivers.prompts[1] == RESUME_PROMPT
        assert len(drivers.calls) == 2
        assert [(r[0], r[1], r[2]) for r in rows] == [("initial", "a", "failed"), ("resume", "a", "succeeded")]
        assert runtime.database.job_record(job.id)["prompt"] == drivers.prompts[0]
    finally:
        await runtime.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("tool_in_resume", [True, False], ids=["tool-in-resume", "no-tool-in-resume"])
async def test_a_failed_resume_ends_the_job_without_a_third_attempt_or_a_fallback(
    tmp_path, tool_in_resume: bool,
) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, Step(RESUMABLE, tool=tool_in_resume), OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", retry=RETRY), target("b")))
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("resume", "a")]
        assert [call[0] for call in drivers.calls] == ["a", "a"]
        assert job.result.next_target == "b"
        assert runtime.live_routing(job)["retry"]["next_target"] == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_gated_provider_stops_the_resume_and_reports_the_next_target(tmp_path, monkeypatch) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, OK)
    monkeypatch.setattr(
        routing, "read_provider", lambda _reader, provider: _FULL if provider == "codex" and drivers.calls else _DISABLED,
    )
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", backend="codex"), target("b")))
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a")]
        assert len(drivers.calls) == 1
        assert job.result.next_target == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_failed_admission_before_the_resume_ends_the_job_without_a_fallback(tmp_path) -> None:
    class OpensCircuit(ScriptedDrivers):
        async def execute(self, *, target, **kwargs):
            result = await super().execute(target=target, **kwargs)
            with self.runtime.database._connection:
                self.runtime.database._connection.execute(
                    "INSERT INTO target_health(target_id, circuit_open_until, cooldown_s) "
                    "VALUES (?, '2999-01-01T00:00:00+00:00', 60) "
                    "ON CONFLICT(target_id) DO UPDATE SET circuit_open_until = excluded.circuit_open_until",
                    (target_execution_key(target),),
                )
            return result

    drivers = OpensCircuit(_TOOL_THEN_FAIL, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a"), target("b")))
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a")]
        assert [call[0] for call in drivers.calls] == ["a"]
        assert job.result.next_target == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_cancel_while_the_quota_is_read_before_the_resume_ends_the_job_cancelled(
    tmp_path, monkeypatch,
) -> None:
    started, release = threading.Event(), threading.Event()

    class Recording(ScriptedDrivers):
        job_id = ""

        async def execute(self, *, env=None, **kwargs):
            self.job_id = (env or {})["REFRACT_JOB_ID"]
            return await super().execute(env=env, **kwargs)

    drivers = Recording(_TOOL_THEN_FAIL, OK)

    def blocking_read(_reader, provider):
        if provider == "codex" and drivers.calls:
            started.set()
            release.wait(5)
        return _DISABLED

    monkeypatch.setattr(routing, "read_provider", blocking_read)
    running = asyncio.create_task(_run(tmp_path, drivers, (target("a", backend="codex"), target("b"))))
    try:
        assert await asyncio.to_thread(started.wait, 5), "the resume quota read never started"
        await drivers.runtime.cancel_job(drivers.job_id)
        runtime, job, rows = await asyncio.wait_for(running, 5)
    finally:
        release.set()
    try:
        assert job.state == "cancelled"
        assert len(drivers.calls) == 1
        assert [r[0] for r in rows] == ["initial"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("case", ["empty-session-id", "no-streaming", "timeout", "idle-timeout"])
async def test_no_resume_without_a_session_id_streaming_or_after_a_timeout(tmp_path, case: str) -> None:
    failure = {
        "empty-session-id": TRANSIENT,
        "no-streaming": RESUMABLE,
        "timeout": DriverResult("RETRYABLE", "sid-1", "", "timed out", "timeout"),
        "idle-timeout": DriverResult("RETRYABLE", "sid-1", "", "no output", "idle_timeout"),
    }[case]
    drivers = ScriptedDrivers(Step(failure, tool=True), OK, probe_fails=("a",) if case == "no-streaming" else ())
    runtime, job, rows = await _run(tmp_path, drivers, (target("a"), target("b")))
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a")]
        assert len(drivers.calls) == 1
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_fresh_job_stores_the_resumed_session_when_the_driver_returns_no_session_id(tmp_path) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, DriverResult("SUCCESS", "", "done", "", ""))
    tgt = target("a")
    runtime, job, rows = await _run(tmp_path, drivers, (tgt,), fresh=True, session="s")
    try:
        assert job.state == "succeeded"
        assert [r[0] for r in rows] == ["initial", "resume"]
        assert runtime.database.session(job.project_id, "s", "worker", target_execution_key(tgt)) == "sid-1"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_fresh_job_with_a_failed_resume_stores_no_session(tmp_path) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, Step(RESUMABLE, tool=True))
    tgt = target("a")
    runtime, job, rows = await _run(tmp_path, drivers, (tgt,), fresh=True, session="s")
    try:
        assert job.state == "failed"
        assert [r[0] for r in rows] == ["initial", "resume"]
        assert runtime.database.session(job.project_id, "s", "worker", target_execution_key(tgt)) == ""
    finally:
        await runtime.close()


def _resume_after_retry(*, resume_tool: bool = True, resume: DriverResult = OK):
    """`initial` fails replay safe, `retry` runs a tool and fails with a session ID, then the `resume` runs."""
    return ScriptedDrivers(TRANSIENT, _TOOL_THEN_FAIL, Step(resume, tool=resume_tool), OK), (target("a", retry=RETRY),)


def _resume_after_fallback(*, resume_tool: bool = True, resume: DriverResult = OK):
    """`initial` on a fails replay safe, `fallback` on b runs a tool and fails with a session ID, then the `resume` runs."""
    return ScriptedDrivers(TRANSIENT, _TOOL_THEN_FAIL, Step(resume, tool=resume_tool), OK), (target("a"), target("b"))


@pytest.mark.asyncio
async def test_a_tool_failure_in_a_retry_resumes_on_the_same_target_with_that_session(tmp_path) -> None:
    drivers, targets = _resume_after_retry()
    runtime, job, rows = await _run(tmp_path, drivers, targets)
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("retry", "a"), ("resume", "a")]
        assert drivers.calls[2] == ("a", "sid-1")
        assert drivers.prompts[2] == RESUME_PROMPT
        assert len(drivers.calls) == 3
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_tool_failure_after_a_fallback_resumes_on_the_fallback_target_with_that_session(tmp_path) -> None:
    drivers, targets = _resume_after_fallback()
    runtime, job, rows = await _run(tmp_path, drivers, targets)
    try:
        assert job.state == "succeeded"
        assert [(r[0], r[1]) for r in rows] == [("initial", "a"), ("fallback", "b"), ("resume", "b")]
        assert drivers.calls[2] == ("b", "sid-1")
        assert drivers.prompts[2] == RESUME_PROMPT
        assert len(drivers.calls) == 3
    finally:
        await runtime.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("tool_in_resume", [True, False], ids=["tool-in-resume", "no-tool-in-resume"])
@pytest.mark.parametrize("sequence,reasons", [
    (_resume_after_retry, [("initial", "a"), ("retry", "a"), ("resume", "a")]),
    (_resume_after_fallback, [("initial", "a"), ("fallback", "b"), ("resume", "b")]),
], ids=["after-retry", "after-fallback"])
async def test_a_failed_resume_after_a_retry_or_a_fallback_ends_the_job_with_no_later_attempt(
    tmp_path, sequence, reasons, tool_in_resume: bool,
) -> None:
    drivers, targets = sequence(resume_tool=tool_in_resume, resume=RESUMABLE)
    runtime, job, rows = await _run(tmp_path, drivers, targets)
    try:
        assert job.state == "failed"
        assert [(r[0], r[1]) for r in rows] == reasons
        assert len(drivers.calls) == 3
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_an_open_question_of_the_failed_attempt_is_expired_before_the_resumed_call_starts(tmp_path) -> None:
    drivers = ScriptedDrivers(Step(RESUMABLE, tool=True, ask=True, keep_open=True), OK)
    runtime, job, _rows = await _run(tmp_path, drivers, (target("a"),))
    try:
        # `wait` returns at the open question, so poll until the job reaches a terminal state.
        async with asyncio.timeout(10):
            while (job := runtime.database.job(job.id)).state == "running":
                await asyncio.sleep(0.02)
        assert job.state == "succeeded"
        assert _attempts(runtime, job) == [("initial", "a"), ("resume", "a")]
        assert drivers.question_states == [[], ["expired"]]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_least_active_executor_routes_using_current_attempt_counts(tmp_path) -> None:
    def prepare(runtime, project) -> None:
        _prepare("least-active")(runtime, project)
        runtime.target_executor._target_active["a"] = 1

    targets = (replace(target("a"), max_concurrency=2), target("b"))
    runtime, job, rows = await _run(tmp_path, ScriptedDrivers(OK), targets, prepare=prepare)
    try:
        assert job.state == "succeeded"
        assert [(row[0], row[1]) for row in rows] == [("initial", "b")]
    finally:
        await runtime.close()


def _new_sessions(runtime, job) -> list[int | None]:
    return [row[0] for row in runtime.database._connection.execute(
        "SELECT new_session FROM attempts WHERE job_id=? ORDER BY seq", (job.id,))]


def _store_session(session_id: str):
    def prepare(runtime, project):
        runtime.database.store_session(
            project_id=project.id, session="s", agent="worker",
            target_key=target_execution_key(runtime.config.targets[0]), backend_session_id=session_id,
        )
    return prepare


@pytest.mark.asyncio
async def test_new_session_is_1_for_an_initial_attempt_with_no_stored_session(tmp_path) -> None:
    runtime, job, _rows = await _run(tmp_path, ScriptedDrivers(OK), (target("a"),), session="s")
    try:
        assert _new_sessions(runtime, job) == [1]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_0_when_a_second_job_resumes_the_stored_session(tmp_path) -> None:
    drivers = ScriptedDrivers(OK, OK)
    runtime, first, _rows = await _run(tmp_path, drivers, (target("a"),), session="s")
    try:
        second = await runtime.wait((await runtime.submit(first.project_id, "worker", "again", session="s")).job_id, 10)
        assert drivers.calls == [("a", ""), ("a", "sid")]
        assert _new_sessions(runtime, first) == [1]
        assert _new_sessions(runtime, second) == [0]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_1_for_a_fresh_job_even_with_a_stored_session(tmp_path) -> None:
    drivers = ScriptedDrivers(OK)
    runtime, job, _rows = await _run(
        tmp_path, drivers, (target("a"),), prepare=_store_session("old"), session="s", fresh=True,
    )
    try:
        assert drivers.calls == [("a", "")]
        assert _new_sessions(runtime, job) == [1]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_0_then_1_when_a_fresh_session_retry_drops_the_stored_session(tmp_path) -> None:
    drivers = ScriptedDrivers(OVERFLOW, OK)
    runtime, job, rows = await _run(
        tmp_path, drivers, (target("a"),), prepare=_store_session("old"), session="s",
    )
    try:
        assert [r[0] for r in rows] == ["initial", "fresh_session"]
        assert drivers.calls == [("a", "old"), ("a", "")]
        assert _new_sessions(runtime, job) == [0, 1]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_0_for_a_resume_attempt_with_the_failed_session_id(tmp_path) -> None:
    drivers = ScriptedDrivers(_TOOL_THEN_FAIL, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a"),))
    try:
        assert [r[0] for r in rows] == ["initial", "resume"]
        assert drivers.calls == [("a", ""), ("a", "sid-1")]
        assert _new_sessions(runtime, job) == [1, 0]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_1_for_a_retry_with_no_session_id(tmp_path) -> None:
    drivers = ScriptedDrivers(TRANSIENT, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", retry=RETRY),))
    try:
        assert [r[0] for r in rows] == ["initial", "retry"]
        assert drivers.calls == [("a", ""), ("a", "")]
        assert _new_sessions(runtime, job) == [1, 1]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_new_session_is_1_when_the_environment_revision_changes_and_0_when_it_stays(tmp_path) -> None:
    revision = ["rev-1"]

    def prepare(runtime, _project):
        runtime.target_executor.environment_resolver = lambda _project, _target_id: ({"K": "v"}, revision[0])

    drivers = ScriptedDrivers(OK, OK, OK)
    tgt = replace(target("a"), env={"K": "v"})
    runtime, first, _rows = await _run(tmp_path, drivers, (tgt,), prepare=prepare, session="s")
    try:
        project_id = first.project_id
        same = await runtime.wait((await runtime.submit(project_id, "worker", "again", session="s")).job_id, 10)
        revision[0] = "rev-2"
        changed = await runtime.wait((await runtime.submit(project_id, "worker", "again", session="s")).job_id, 10)
        assert drivers.calls == [("a", ""), ("a", "sid"), ("a", "")]
        assert [_new_sessions(runtime, job) for job in (first, same, changed)] == [[1], [0], [1]]
    finally:
        await runtime.close()


def _attempt_sessions(runtime, job) -> list[str | None]:
    return [row[0] for row in runtime.database._connection.execute(
        "SELECT backend_session_id FROM attempts WHERE job_id=? ORDER BY seq", (job.id,))]


@pytest.mark.asyncio
async def test_each_attempt_records_the_worker_session_it_used(tmp_path) -> None:
    drivers = ScriptedDrivers(OK, OK)
    runtime, first, _rows = await _run(tmp_path, drivers, (target("a"),), session="s")
    try:
        second = await runtime.wait((await runtime.submit(first.project_id, "worker", "again", session="s")).job_id, 10)
        assert drivers.calls == [("a", ""), ("a", "sid")]
        assert _attempt_sessions(runtime, first) == ["sid"]
        assert _attempt_sessions(runtime, second) == ["sid"]
        detail = runtime.database.job_detail(second.id)
        assert detail is not None and detail["backend_session_id"] == "sid"
        assert [item["backend_session_id"] for item in detail["attempts"]] == ["sid"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_fresh_session_retry_records_the_new_session_beside_the_old_one(tmp_path) -> None:
    drivers = ScriptedDrivers(OVERFLOW, OK)
    runtime, job, rows = await _run(
        tmp_path, drivers, (target("a"),), prepare=_store_session("old"), session="s",
    )
    try:
        assert [r[0] for r in rows] == ["initial", "fresh_session"]
        assert _attempt_sessions(runtime, job) == ["old", "sid"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_an_attempt_without_a_reported_session_records_none(tmp_path) -> None:
    drivers = ScriptedDrivers(TRANSIENT, OK)
    runtime, job, rows = await _run(tmp_path, drivers, (target("a", retry=RETRY),))
    try:
        assert [r[0] for r in rows] == ["initial", "retry"]
        assert _attempt_sessions(runtime, job) == [None, "sid"]
    finally:
        await runtime.close()

