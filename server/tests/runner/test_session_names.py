"""Session names at admission: a caller session must not collide with a board phase session key."""

from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path

import pytest

from refract.models import OrchestrationError
from refract.runner.planning import execution_plan_data, resolve_execution_plan
from refract.runtime import Runtime
from tests.orchestration_helpers import FakeDrivers, register_project, repository
from tests.orchestration_helpers import config as make_config

PHASES = [{"number": 1, "title": "One", "files": ["one"], "depends_on": []}]
RESERVED_ACTION = "Pass a session name that does not contain ':phase:', then call submit again."


def _make_runtime(tmp_path: Path) -> Runtime:
    runtime = Runtime(replace(make_config(tmp_path / "home"), max_jobs=4))
    runtime.drivers = FakeDrivers()
    return runtime


def _job_count(runtime: Runtime) -> int:
    return runtime.database._connection.execute("SELECT COUNT(*) FROM jobs").fetchone()[0]


def _assert_reserved(raised: pytest.ExceptionInfo[OrchestrationError], session: str) -> None:
    assert raised.value.code == "invalid_request"
    assert raised.value.next_action == RESERVED_ACTION
    assert str(raised.value) == f"Session {session!r} contains ':phase:', which Refract reserves for board phase jobs."


@pytest.mark.asyncio
async def test_unphased_submit_rejects_a_session_that_names_a_phase_session_key(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)

        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit(project.id, "worker", "work", session="plan:phase:1")

        _assert_reserved(raised, "plan:phase:1")
        assert _job_count(runtime) == 0
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_phase_submit_rejects_a_session_that_names_a_phase_session_key(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)

        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit(project.id, "worker", "work", session="plan:phase:1", phase=1)

        _assert_reserved(raised, "plan:phase:1")
        assert _job_count(runtime) == 0
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_from_job_rejects_a_stored_session_that_names_a_phase_session_key(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        plan = resolve_execution_plan("worker", runtime.catalog, "balanced")
        runtime.database.create_job(
            job_id="j-source",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="work",
            plan_json=json.dumps(execution_plan_data(plan)),
            session="plan:phase:1",
        )
        with runtime.database._connection:
            runtime.database._connection.execute("UPDATE jobs SET state='failed' WHERE id=?", ("j-source",))

        with pytest.raises(OrchestrationError) as raised:
            await runtime.submit_from_job("j-source", project_id=project.id)

        _assert_reserved(raised, "plan:phase:1")
        assert _job_count(runtime) == 1
    finally:
        await runtime.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("session", ["plan", "plan:phase", "phase:1", "plan-phase-1", "plan:phases:1"])
async def test_submit_accepts_a_session_without_the_phase_marker(tmp_path: Path, session: str) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))

        sub = await runtime.submit(project.id, "worker", "work", session=session)

        assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"
        assert runtime.database.job_record(sub.job_id)["session"] == session
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_board_phase_submit_still_uses_the_board_slug_as_session(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)

        sub = await runtime.submit(project.id, "worker", "work", session="plan", phase=1)

        assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"
        assert runtime.database.job_record(sub.job_id)["session"] == "plan"
    finally:
        await runtime.close()
