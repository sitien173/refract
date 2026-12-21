from __future__ import annotations

import asyncio
import os
import stat
import time
from pathlib import Path

import pytest

from refract.config import load_config
from refract.runner.drivers import DriverResult
from refract.runner.jobs import JobRunner
from refract.runner.planning import target_execution_key
from refract.runtime import OrchestrationError, Runtime
from refract.scheduling.cancel import CancelEvent
from tests.orchestration_helpers import register_project, repository

_CONFIG = '''schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "a"
backend = "codex"

[[targets]]
id = "b"
backend = "claude"

[profiles.balanced]
advise = ["a", "b"]
review = ["a", "b"]
worker = ["a", "b"]
'''


class _Drivers:
    def __init__(self, outcomes: dict[str, str] | None = None) -> None:
        self.outcomes = outcomes or {}
        self.executed: list[str] = []

    @staticmethod
    async def supports_structured_streaming(_target, cancel_event=None): return True

    @staticmethod
    def available(_target): return True

    async def execute(self, *, target, on_event=None, **_kwargs):
        self.executed.append(target.id)
        if self.outcomes.get(target.id) == "fail":
            # A tool ran, so the attempt is not replay safe and the job ends without automatic fallback.
            if on_event:
                await on_event({"kind": "tool.started", "tool_name": "bash"})
            return DriverResult("TARGET_FATAL", "", "", "boom", "target_fatal")
        return DriverResult("SUCCESS", f"session-{target.id}", f"done by {target.id}", "", "")


async def _runtime(tmp_path: Path, drivers: _Drivers | None = None) -> tuple[Runtime, object, _Drivers]:
    config_path = tmp_path / "config.toml"
    config_path.write_text(_CONFIG, encoding="utf-8")
    runtime = Runtime(load_config(config_path))
    root = tmp_path / "project"
    root.mkdir()
    project = register_project(runtime, str(root))
    drivers = drivers or _Drivers()
    runtime.drivers = drivers
    await runtime.start()
    return runtime, project, drivers


async def _run(runtime: Runtime, project, prompt: str = "x", session: str = "s") -> object:
    submitted = await runtime.submit(project.id, "advise", prompt, session=session)
    return await runtime.wait(submitted.job_id, 5)


async def _result_file(runtime: Runtime, job_id: str, text: str) -> bytes:
    """Return the result file once it holds `text`; the runner writes it after the terminal commit."""
    path = runtime.database.result_path(job_id)
    deadline = time.monotonic() + 5
    while not (path.exists() and path.read_bytes() == text.encode("utf-8")) and time.monotonic() < deadline:
        await asyncio.sleep(0.01)
    return path.read_bytes()


def _set_sticky(runtime: Runtime, project, target: str, session: str = "s", agent: str = "advise") -> None:
    runtime.database._connection.execute(
        "INSERT OR REPLACE INTO session_routes(project_id, session, agent, sticky_target, updated_at) VALUES (?, ?, ?, ?, 'now')",
        (project.id, session, agent, target),
    )
    runtime.database._connection.commit()


def _open_circuit(runtime: Runtime, target: str) -> None:
    key = target_execution_key(next(item for item in runtime.catalog.targets if item.id == target))
    runtime.database._connection.execute(
        "INSERT OR REPLACE INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, probe_job_id) VALUES (?, 1, '2999-01-01T00:00:00+00:00', 60, '')",
        (key,),
    )
    runtime.database._connection.commit()


def test_resolve_project_from_subdirectory_uses_git_root(tmp_path) -> None:
    root = repository(tmp_path)
    nested = root / "src" / "deep"
    nested.mkdir(parents=True)
    config_path = tmp_path / "config.toml"
    config_path.write_text(_CONFIG, encoding="utf-8")
    runtime = Runtime(load_config(config_path))
    try:
        from_nested = runtime.resolve_project(str(nested))
        from_root = runtime.resolve_project(str(root))
        assert from_nested.root == root.resolve().as_posix()
        assert from_nested.id == from_root.id
        assert len(runtime.database.projects()) == 1
    finally:
        runtime.database.close()


def test_resolve_project_outside_git_uses_the_directory(tmp_path) -> None:
    plain = tmp_path / "plain"
    plain.mkdir()
    config_path = tmp_path / "config.toml"
    config_path.write_text(_CONFIG, encoding="utf-8")
    runtime = Runtime(load_config(config_path))
    try:
        project = runtime.resolve_project(str(plain))
        assert project.root == plain.resolve().as_posix()
        assert [item.root for item in runtime.database.projects()] == [plain.resolve().as_posix()]
        with pytest.raises(OrchestrationError) as raised:
            runtime.resolve_project(str(plain / "missing"))
        assert raised.value.code == "invalid_path"
    finally:
        runtime.database.close()


def test_resolve_project_path_is_not_shell_interpreted(tmp_path) -> None:
    root = repository(tmp_path)
    hostile = root / "x; touch pwned $(touch pwned2)"
    hostile.mkdir()
    config_path = tmp_path / "config.toml"
    config_path.write_text(_CONFIG, encoding="utf-8")
    runtime = Runtime(load_config(config_path))
    try:
        project = runtime.resolve_project(str(hostile))
        assert project.root == root.resolve().as_posix()
        assert not list(tmp_path.rglob("pwned*"))
    finally:
        runtime.database.close()


@pytest.mark.asyncio
async def test_success_records_sticky_target_and_next_submit_prefers_it(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        _set_sticky(runtime, project, "b")
        job = await _run(runtime, project)
        assert job.state == "succeeded"
        assert job.target_id == "b"
        assert drivers.executed == ["b"]
        assert runtime.database.sticky_target(project.id, "s", "advise") == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_sticky_target_removed_from_profile_falls_back_to_profile_order(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        _set_sticky(runtime, project, "gone")
        job = await _run(runtime, project)
        assert drivers.executed == ["a"]
        assert runtime.database.sticky_target(project.id, "s", "advise") == "a"
        assert job.state == "succeeded"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_sticky_target_with_open_circuit_falls_back_and_success_updates_it(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        _set_sticky(runtime, project, "b")
        _open_circuit(runtime, "b")
        job = await _run(runtime, project)
        assert job.state == "succeeded"
        assert drivers.executed == ["a"]
        assert runtime.database.sticky_target(project.id, "s", "advise") == "a"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_failed_job_does_not_change_sticky_target(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path, _Drivers({"a": "fail"}))
    try:
        _set_sticky(runtime, project, "a")
        job = await _run(runtime, project)
        assert job.state == "failed"
        assert runtime.database.sticky_target(project.id, "s", "advise") == "a"
    finally:
        await runtime.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["succeeded", "failed", "cancelled", "interrupted"])
async def test_retry_creates_new_job_and_never_mutates_source(tmp_path, state) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        source = await _run(runtime, project, prompt="original")
        runtime.database.finish_job(source.id, state, text="source text", target="a")
        before = runtime.database.job_record(source.id)
        source_file = await _result_file(runtime, source.id, source.result.text)

        retried = await runtime.submit_from_job(source.id)
        job = await runtime.wait(retried.job_id, 5)

        assert retried.job_id != source.id
        assert job.from_job == source.id
        assert job.state == "succeeded"
        assert job.target_id == "b"
        assert drivers.executed[-1] == "b"
        assert runtime.database.job_record(job.id)["prompt"] == "original"
        assert runtime.database.job_record(job.id)["session"] == "s"
        assert runtime.database.job_record(source.id) == before
        assert runtime.database.result_path(source.id).read_bytes() == source_file
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_with_target_pins_that_target_including_the_same_one(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        source = await _run(runtime, project)
        assert source.target_id == "a"
        retried = await runtime.submit_from_job(source.id, target="a")
        job = await runtime.wait(retried.job_id, 5)
        assert job.target_id == "a"
        assert drivers.executed == ["a", "a"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_with_unknown_target_lists_profile_targets(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        source = await _run(runtime, project)
        jobs_before = len(runtime.database.jobs(project.id))
        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit_from_job(source.id, target="nope")
        assert raised.value.code == "invalid_request"
        assert "a, b" in str(raised.value)
        assert len(runtime.database.jobs(project.id)) == jobs_before
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_pins_the_routed_next_target_before_profile_order(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path, _Drivers({"b": "fail"}))
    try:
        _set_sticky(runtime, project, "b")
        source = await _run(runtime, project)
        assert source.state == "failed"
        assert source.target_id == "b"
        assert source.result.next_target == "a"
        retried = await runtime.submit_from_job(source.id)
        job = await runtime.wait(retried.job_id, 5)
        assert job.target_id == "a"
        assert drivers.executed == ["b", "a"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_without_a_following_healthy_target_is_unavailable(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path, _Drivers({"b": "fail"}))
    try:
        _set_sticky(runtime, project, "b")
        source = await _run(runtime, project)
        assert source.state == "failed"
        assert source.target_id == "b"
        runtime.database._connection.execute("UPDATE jobs SET next_target='' WHERE id=?", (source.id,))
        runtime.database._connection.commit()
        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit_from_job(source.id)
        assert raised.value.code == "targets_unavailable"
        assert "a, b" in raised.value.next_action
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_from_active_state_is_invalid_state(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        source = await _run(runtime, project)
        runtime.database._connection.execute("UPDATE jobs SET state='running' WHERE id=?", (source.id,))
        runtime.database._connection.commit()
        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit_from_job(source.id)
        assert raised.value.code == "invalid_state"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_next_target_is_plain_name_of_following_healthy_target(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path, _Drivers({"a": "fail"}))
    try:
        job = await _run(runtime, project)
        assert job.state == "failed"
        assert job.target_id == "a"
        assert runtime.live_routing(job)["retry"]["next_target"] == "b"
        _open_circuit(runtime, "b")
        assert runtime.live_routing(job)["retry"]["next_target"] == "b"  # the runner's decision at finish time
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_result_text_is_written_to_private_file_under_state_directory(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path, _Drivers({"b": "fail"}))
    try:
        succeeded = await _run(runtime, project)
        path = runtime.database.result_path(succeeded.id)
        assert path == runtime.config.home / "results" / f"{succeeded.id}.md"
        assert path.read_text(encoding="utf-8") == "done by a"
        assert os.name == "nt" or stat.S_IMODE(path.stat().st_mode) == 0o600  # file modes are POSIX-only

        _open_circuit(runtime, "a")
        failed = await _run(runtime, project, session="other")
        assert failed.state == "failed"
        assert runtime.database.result_path(failed.id).read_text(encoding="utf-8") == ""
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_stream_events_carry_integer_epoch_millisecond_ts(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        submitted = await runtime.submit(project.id, "advise", "x", session="s")
        await runtime.wait(submitted.job_id, 5)
        target = runtime.catalog.targets[0]
        before = time.time_ns() // 1_000_000
        await runtime.target_executor._record_stream_event(submitted.job_id, 1, target, {"kind": "text", "data": {}})
        after = time.time_ns() // 1_000_000

        events, _last, _more, _exists = runtime.database.read_stream(submitted.job_id, 0, 500)
        stamped = [event for event in events if event["kind"] == "text"]
        assert len(stamped) == 1
        assert type(stamped[0]["ts"]) is int
        assert before <= stamped[0]["ts"] <= after
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_running_is_published_once_after_start_and_before_terminal(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        with runtime.hub.subscribe() as subscription:
            submitted = await runtime.submit(project.id, "advise", "x", session="s")
            signals: list[tuple[str, str]] = []
            while ("terminal" not in [kind for _id, kind in signals]):
                assert await subscription.wait(5)
                subscription.clear()
                signals.extend(subscription.drain())

        kinds = [kind for job_id, kind in signals if job_id == submitted.job_id]
        assert kinds.count("running") == 1
        assert kinds.index("queued") < kinds.index("running") < kinds.index("terminal")
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_running_is_not_published_when_cancel_wins_the_start_transition(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        started: list[str] = []
        runner = JobRunner(
            runtime.database, runtime.target_executor, is_closing=lambda: False, on_started=started.append,
        )
        runtime.database.start_job = lambda _job_id: False  # cancel owns the queued-to-running transition
        submitted = await runtime.submit(project.id, "advise", "x", session="s")
        await runner.run(submitted.job_id, CancelEvent())

        assert started == []
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_a_raising_started_callback_does_not_fail_the_job(tmp_path) -> None:
    runtime, project, _drivers = await _runtime(tmp_path)
    try:
        def boom(_job_id: str) -> None:
            raise RuntimeError("callback failed")

        runtime.runner.on_started = boom

        job = await _run(runtime, project)

        assert job.state == "succeeded"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_review_of_ignores_excluded_sticky_target_and_runs_on_next_independent_target(tmp_path) -> None:
    runtime, project, drivers = await _runtime(tmp_path)
    try:
        impl_sub = await runtime.submit(project.id, "worker", "write code", session="worker")
        worker = await runtime.wait(impl_sub.job_id, 5)
        assert worker.target_id == "a"

        _set_sticky(runtime, project, "a", session="rev", agent="review")
        review_sub = await runtime.submit(
            project.id, "review", "review code", session="rev", review_of=[worker.id]
        )
        review = await runtime.wait(review_sub.job_id, 5)

        assert review.state == "succeeded"
        assert review.target_id == "b"
        assert drivers.executed == ["a", "b"]
        assert runtime.database.sticky_target(project.id, "rev", "review") == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_retry_of_review_job_reapplies_exclusion_for_following_and_excluded_source_target(tmp_path) -> None:
    import json

    three_target_config = '''schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "a"
backend = "codex"

[[targets]]
id = "b"
backend = "claude"

[[targets]]
id = "c"
backend = "pi"

[profiles.balanced]
review = ["a", "b", "c"]
worker = ["a", "b", "c"]
'''
    config_path = tmp_path / "config.toml"
    config_path.write_text(three_target_config, encoding="utf-8")
    runtime = Runtime(load_config(config_path))
    root = tmp_path / "project"
    root.mkdir()
    project = register_project(runtime, str(root))
    drivers = _Drivers()
    runtime.drivers = drivers
    await runtime.start()
    try:
        impl_sub = await runtime.submit(project.id, "worker", "build")
        worker = await runtime.wait(impl_sub.job_id, 5)
        assert worker.target_id == "a"

        review_sub = await runtime.submit(project.id, "review", "review", review_of=[worker.id])
        review = await runtime.wait(review_sub.job_id, 5)
        assert review.target_id == "b"

        # Retry without target advances to the next independent target in the reduced list.
        retry_next = await runtime.submit_from_job(review.id)
        next_job = await runtime.wait(retry_next.job_id, 5)
        assert next_job.state == "succeeded"
        assert next_job.target_id == "c"
        next_plan = json.loads(runtime.database.job_record(next_job.id)["plan_json"])
        assert next_plan["review_of"] == [worker.id]
        assert next_plan["excluded_targets"] == ["a"]

        # Pinning the excluded target fails with invalid_request.
        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit_from_job(review.id, target="a")
        assert raised.value.code == "invalid_request"
        assert "b, c" in str(raised.value)

        # When the current profile makes the source target excluded, following_target starts from the reduced list start.
        updated_config = '''schema_version = 4

[daemon]
default_profile = "balanced"

[[targets]]
id = "d"
backend = "agy"

[[targets]]
id = "b"
backend = "codex"

[[targets]]
id = "c"
backend = "pi"

[profiles.balanced]
review = ["d", "b", "c"]
worker = ["d", "b", "c"]
'''
        config_path.write_text(updated_config, encoding="utf-8")
        runtime.publish_configuration()
        retry_from_excluded = await runtime.submit_from_job(review.id)
        restarted = await runtime.wait(retry_from_excluded.job_id, 5)
        assert restarted.state == "succeeded"
        assert restarted.target_id == "d"
        restarted_plan = json.loads(runtime.database.job_record(restarted.id)["plan_json"])
        assert restarted_plan["review_of"] == [worker.id]
        assert restarted_plan["excluded_targets"] == ["b"]
    finally:
        await runtime.close()
