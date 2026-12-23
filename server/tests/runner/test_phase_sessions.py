"""Phase-scoped worker sessions: scheduler keys, session locks, stored sessions, Agy dirs, and concurrency."""

from __future__ import annotations

import asyncio
import hashlib
import json
import os
import sys
import time
from dataclasses import replace
from pathlib import Path

import pytest

from refract.config import TargetConfig, TargetSelection
from refract.runner.drivers import DriverResult
from refract.runner.instructions import agy_session_dir
from refract.runner.planning import (
    execution_plan_data,
    resolve_execution_plan,
    target_execution_key,
)
from refract.runner.session_scope import phase_session
from refract.runtime import Runtime
from refract.store import sessions
from tests.launchers import install_launcher
from tests.orchestration_helpers import FakeDrivers, register_project, repository
from tests.orchestration_helpers import config as make_config

PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]

_FAKE_CLAUDE_SCRIPT = """import json
import re
import sys
import time
from pathlib import Path

coord = Path(sys.argv[1])
argv = sys.argv[2:]
if "--version" in argv or "--help" in argv or "-h" in argv:
    sys.exit(0)
stdin_text = sys.stdin.read()
text = stdin_text + "\\n" + " ".join(argv)
match = re.search(r"LABEL:([a-z0-9_-]+)", text)
if match is None:
    sys.exit(0)
label = match.group(1)

started = coord / f"{label}.started"
started.write_text(f"{time.monotonic():.6f}\\n", encoding="utf-8")

release = coord / f"{label}.release"
deadline = time.monotonic() + 60.0
while not release.exists() and time.monotonic() < deadline:
    time.sleep(0.02)

finished = coord / f"{label}.finished"
finished.write_text(f"{time.monotonic():.6f}\\n", encoding="utf-8")

payload = {
    "type": "result",
    "subtype": "success",
    "result": f"ok:{label}",
    "session_id": f"sid-{label}",
}
sys.stdout.write(json.dumps(payload) + "\\n")
sys.stdout.flush()
"""


def _make_runtime(
    tmp_path: Path,
    targets: tuple[TargetConfig, ...] | None = None,
    *,
    max_jobs: int = 4,
) -> Runtime:
    resolved_targets = targets or (TargetConfig(id="primary", backend="codex", max_concurrency=4),)
    base = make_config(tmp_path / "home", resolved_targets)
    catalog = replace(base, max_jobs=max_jobs)
    return Runtime(catalog)


def _create_queued_job(
    runtime: Runtime,
    project_id: str,
    job_id: str,
    *,
    session: str = "plan",
    agent: str = "worker",
    fresh: bool = False,
    board_id: str | None = None,
    phase: int | None = None,
) -> None:
    plan = resolve_execution_plan(agent, runtime.catalog, "balanced")
    runtime.database.create_job(
        job_id=job_id,
        project_id=project_id,
        agent=agent,
        profile="balanced",
        prompt=f"run {job_id}",
        plan_json=json.dumps(execution_plan_data(plan)),
        session=session,
        fresh=fresh,
        board_id=board_id,
        phase=phase,
    )


async def _wait_until(predicate, *, timeout_s: float = 3.0, interval_s: float = 0.02) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if predicate():
            return True
        await asyncio.sleep(interval_s)
    return predicate()


@pytest.mark.parametrize(
    ("session", "phase", "expected"),
    [
        ("plan", None, "plan"),
        ("plan", 1, "plan:phase:1"),
        ("plan", 2, "plan:phase:2"),
        ("plan", 0, "plan:phase:0"),
    ],
    ids=["unphased", "phase-1", "phase-2", "phase-0"],
)
def test_phase_session_scopes_board_phases_and_leaves_unphased_sessions_unchanged(
    session: str, phase: int | None, expected: str,
) -> None:
    assert phase_session(session, phase) == expected
    assert sessions.phase_session(session, phase) == expected


def test_runner_session_scope_exports_the_store_phase_session() -> None:
    assert phase_session is sessions.phase_session


@pytest.mark.asyncio
async def test_enqueue_record_uses_phase_scoped_scheduler_key_and_preserves_unphased_key(
    tmp_path: Path,
) -> None:
    runtime = _make_runtime(tmp_path)
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        board = runtime.database.create_board(project.id, "plan", PHASES)
        _create_queued_job(runtime, project.id, "j-p1", board_id=board.id, phase=1)
        _create_queued_job(runtime, project.id, "j-p2", board_id=board.id, phase=2)
        _create_queued_job(runtime, project.id, "j-plain", board_id=None, phase=None)

        for job_id in ("j-p1", "j-p2", "j-plain"):
            await runtime._enqueue_record(job_id)

        assert runtime.scheduler._current["j-p1"].session_key == (project.id, "plan:phase:1", "worker")
        assert runtime.scheduler._current["j-p2"].session_key == (project.id, "plan:phase:2", "worker")
        assert runtime.scheduler._current["j-plain"].session_key == (project.id, "plan", "worker")
        assert runtime.database.job_record("j-p1")["session"] == "plan"
        assert runtime.database.job_record("j-p2")["session"] == "plan"
        assert runtime.database.job_record("j-plain")["session"] == "plan"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_job_runner_holds_phase_scoped_session_lock(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    entered: set[str] = set()
    all_entered = asyncio.Event()
    release = asyncio.Event()

    class HoldDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, **kwargs) -> DriverResult:
            entered.add(prompt)
            if len(entered) == 3:
                all_entered.set()
            await release.wait()
            return DriverResult("SUCCESS", "sid", "done", "", "")

    runtime.drivers = HoldDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        board = runtime.database.create_board(project.id, "plan", PHASES)
        j1 = await runtime.submit(project.id, "worker", "one", session="plan", phase=1)
        j2 = await runtime.submit(project.id, "worker", "two", session="plan", phase=2)
        jp = await runtime.submit(project.id, "worker", "plain", session="plan")
        assert board.id is not None

        try:
            await asyncio.wait_for(all_entered.wait(), 3.0)
            keys = set(runtime.target_executor._session_locks)
            assert (project.id, "plan:phase:1", "worker") in keys
            assert (project.id, "plan:phase:2", "worker") in keys
            assert (project.id, "plan", "worker") in keys
        finally:
            release.set()
            for sub in (j1, j2, jp):
                assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"
    finally:
        release.set()
        await runtime.close()


@pytest.mark.asyncio
async def test_resumed_phase_job_reuses_its_own_worker_session_and_ignores_other_phases(
    tmp_path: Path,
) -> None:
    target = TargetConfig(id="primary", backend="codex", max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,))
    seen: dict[str, str] = {}
    replies = {"p1-init": "sid-p1", "p2-init": "sid-p2", "plain-init": "sid-plain"}

    class RecordingDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, session_id: str, **kwargs) -> DriverResult:
            seen[prompt] = session_id
            return DriverResult("SUCCESS", replies.get(prompt, session_id), "done", "", "")

    runtime.drivers = RecordingDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)
        target_key = target_execution_key(target)

        p1_init = await runtime.submit(project.id, "worker", "p1-init", session="plan", phase=1, fresh=False)
        p2_init = await runtime.submit(project.id, "worker", "p2-init", session="plan", phase=2, fresh=False)
        plain_init = await runtime.submit(project.id, "worker", "plain-init", session="plan", fresh=False)
        for sub in (p1_init, p2_init, plain_init):
            assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"

        assert runtime.database.session(project.id, "plan:phase:1", "worker", target_key) == "sid-p1"
        assert runtime.database.session(project.id, "plan:phase:2", "worker", target_key) == "sid-p2"
        assert runtime.database.session(project.id, "plan", "worker", target_key) == "sid-plain"

        p1_resume = await runtime.submit(project.id, "worker", "p1-resume", session="plan", phase=1, fresh=False)
        p2_resume = await runtime.submit(project.id, "worker", "p2-resume", session="plan", phase=2, fresh=False)
        plain_resume = await runtime.submit(project.id, "worker", "plain-resume", session="plan", fresh=False)
        for sub in (p1_resume, p2_resume, plain_resume):
            assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"

        assert seen["p1-resume"] == "sid-p1"
        assert seen["p2-resume"] == "sid-p2"
        assert seen["plain-resume"] == "sid-plain"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_phase_scope_applies_before_env_scope_for_worker_sessions(tmp_path: Path) -> None:
    target = TargetConfig(id="primary", backend="codex", env={"ENDPOINT": "example"}, max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,))
    seen: dict[str, str] = {}
    replies = {"p1-init": "sid-p1-env", "p2-init": "sid-p2-env", "plain-init": "sid-plain-env"}

    class RecordingDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, session_id: str, **kwargs) -> DriverResult:
            seen[prompt] = session_id
            return DriverResult("SUCCESS", replies.get(prompt, session_id), "done", "", "")

    runtime.drivers = RecordingDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)
        target_key = target_execution_key(target)
        _, revision_context = runtime.catalogs.resolve_target_environment(project, target.id)
        revision = hashlib.sha256((project.id + revision_context).encode()).hexdigest()[:20]
        env_target_key = f"{target_key}:env:{revision}"

        p1_init = await runtime.submit(project.id, "worker", "p1-init", session="plan", phase=1, fresh=False)
        p2_init = await runtime.submit(project.id, "worker", "p2-init", session="plan", phase=2, fresh=False)
        plain_init = await runtime.submit(project.id, "worker", "plain-init", session="plan", fresh=False)
        for sub in (p1_init, p2_init, plain_init):
            assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"

        assert runtime.database.session(project.id, f"plan:phase:1:env:{revision}", "worker", env_target_key) == "sid-p1-env"
        assert runtime.database.session(project.id, f"plan:phase:2:env:{revision}", "worker", env_target_key) == "sid-p2-env"
        assert runtime.database.session(project.id, f"plan:env:{revision}", "worker", env_target_key) == "sid-plain-env"

        p1_resume = await runtime.submit(project.id, "worker", "p1-resume", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(p1_resume.job_id, 10)).state == "succeeded"
        assert seen["p1-resume"] == "sid-p1-env"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_phase_jobs_use_distinct_agy_session_directories(tmp_path: Path) -> None:
    target = TargetConfig(id="agy-target", backend="agy", max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,))
    run_dirs: dict[str, Path] = {}

    class DirDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, run_dir: Path | None = None, **kwargs) -> DriverResult:
            assert run_dir is not None
            run_dirs[prompt] = run_dir
            return DriverResult("SUCCESS", "sid", "done", "", "")

    runtime.drivers = DirDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)
        target_key = target_execution_key(target)

        j1 = await runtime.submit(project.id, "worker", "p1", session="plan", phase=1)
        j2 = await runtime.submit(project.id, "worker", "p2", session="plan", phase=2)
        jp = await runtime.submit(project.id, "worker", "plain", session="plan")
        for sub in (j1, j2, jp):
            assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"

        assert run_dirs["p1"] == agy_session_dir(runtime.config.home, project.id, "plan:phase:1", "worker", target_key)
        assert run_dirs["p2"] == agy_session_dir(runtime.config.home, project.id, "plan:phase:2", "worker", target_key)
        assert run_dirs["plain"] == agy_session_dir(runtime.config.home, project.id, "plan", "worker", target_key)
        assert len(set(run_dirs.values())) == 3
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_phase_job_reads_phase_scoped_sticky_target_and_ignores_unscoped_route(
    tmp_path: Path,
) -> None:
    targets = (
        TargetConfig(id="a", backend="codex", max_concurrency=4),
        TargetConfig(id="b", backend="claude", max_concurrency=4),
    )
    selection = TargetSelection(("a", "b"), strategy="round-robin")
    base = make_config(tmp_path / "home", targets)
    catalog = replace(
        base,
        max_jobs=4,
        profiles={"balanced": {name: selection for name in ("worker", "review", "advise", "general")}},
    )
    runtime = Runtime(catalog)
    chosen: dict[str, str] = {}

    class TargetDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, target: TargetConfig, **kwargs) -> DriverResult:
            chosen[prompt] = target.id
            return DriverResult("SUCCESS", "sid", "done", "", "")

    runtime.drivers = TargetDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)
        sessions.set_sticky_target(runtime.database._connection, project.id, "plan", "worker", "b")
        sessions.set_sticky_target(runtime.database._connection, project.id, "plan:phase:1", "worker", "b")

        p1 = await runtime.submit(project.id, "worker", "p1", session="plan", phase=1, fresh=False)
        p2 = await runtime.submit(project.id, "worker", "p2", session="plan", phase=2, fresh=False)
        plain = await runtime.submit(project.id, "worker", "plain", session="plan", fresh=False)
        for sub in (p1, p2, plain):
            assert (await runtime.wait(sub.job_id, 10)).state == "succeeded"

        assert chosen["p1"] == "b"
        assert chosen["p2"] == "a"
        assert chosen["plain"] == "b"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_succeeded_phase_job_writes_sticky_target_under_its_phase_scope(tmp_path: Path) -> None:
    targets = (
        TargetConfig(id="a", backend="codex", max_concurrency=4),
        TargetConfig(id="b", backend="claude", max_concurrency=4),
    )
    selection = TargetSelection(("a", "b"), strategy="round-robin")
    base = make_config(tmp_path / "home", targets)
    catalog = replace(
        base,
        max_jobs=4,
        profiles={"balanced": {name: selection for name in ("worker", "review", "advise", "general")}},
    )
    runtime = Runtime(catalog)

    class TargetDrivers(FakeDrivers):
        async def execute(self, *, target: TargetConfig, **kwargs) -> DriverResult:
            return DriverResult("SUCCESS", "sid", "done", "", "")

    runtime.drivers = TargetDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)
        connection = runtime.database._connection

        p1 = await runtime.submit(project.id, "worker", "p1", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(p1.job_id, 10)).state == "succeeded"
        p1_target = runtime.database.job(p1.job_id).target_id
        assert p1_target
        assert sessions.sticky_target(connection, project.id, "plan:phase:1", "worker") == p1_target
        assert sessions.sticky_target(connection, project.id, "plan", "worker") == ""
        assert sessions.sticky_target(connection, project.id, "plan:phase:2", "worker") == ""

        plain = await runtime.submit(project.id, "worker", "plain", session="plan", fresh=False)
        assert (await runtime.wait(plain.job_id, 10)).state == "succeeded"
        plain_target = runtime.database.job(plain.job_id).target_id
        assert sessions.sticky_target(connection, project.id, "plan", "worker") == plain_target
        assert sessions.sticky_target(connection, project.id, "plan:phase:1", "worker") == p1_target
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_fake_cli_runs_phase_one_and_two_concurrently_and_serializes_same_phase(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    coord = tmp_path / "coord"
    coord.mkdir()
    script = tmp_path / "fake_claude_barrier.py"
    script.write_text(_FAKE_CLAUDE_SCRIPT, encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "claude", script, [str(coord)])
    monkeypatch.setenv("PATH", os.pathsep.join([str(bin_dir), str(Path(sys.executable).parent), os.environ.get("PATH", "")]))

    target = TargetConfig(id="primary", backend="claude", max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,), max_jobs=4)
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        runtime.database.create_board(project.id, "plan", PHASES)

        p1a = await runtime.submit(project.id, "worker", "LABEL:p1a", session="plan", phase=1, fresh=False)
        p2a = await runtime.submit(project.id, "worker", "LABEL:p2a", session="plan", phase=2, fresh=False)

        both_started = await _wait_until(
            lambda: (coord / "p1a.started").exists() and (coord / "p2a.started").exists(),
            timeout_s=60.0,
        )
        assert both_started, "Phase 1 and phase 2 fake CLI jobs did not start concurrently"
        assert runtime.database.job(p1a.job_id).state == "running"
        assert runtime.database.job(p2a.job_id).state == "running"

        # A second job of phase 1 must stay queued while p1a still holds phase 1's session.
        p1b = await runtime.submit(project.id, "worker", "LABEL:p1b", session="plan", phase=1, fresh=False)
        await asyncio.sleep(0.3)
        assert runtime.database.job(p1b.job_id).state == "queued"
        assert not (coord / "p1b.started").exists()
        assert runtime.database.job_attempts(p1b.job_id) == []

        for label in ("p1a", "p2a", "p1b"):
            (coord / f"{label}.release").write_text("go\n", encoding="utf-8")

        for sub in (p1a, p2a, p1b):
            assert (await runtime.wait(sub.job_id, 60)).state == "succeeded"

        p1a_finished = float((coord / "p1a.finished").read_text(encoding="utf-8").strip())
        p1b_started = float((coord / "p1b.started").read_text(encoding="utf-8").strip())
        assert p1b_started >= p1a_finished

        target_key = target_execution_key(target)
        assert runtime.database.session(project.id, "plan:phase:1", "worker", target_key) == "sid-p1b"
        assert runtime.database.session(project.id, "plan:phase:2", "worker", target_key) == "sid-p2a"
        for sub in (p1a, p2a, p1b):
            assert runtime.database.job_record(sub.job_id)["session"] == "plan"
    finally:
        for label in ("p1a", "p2a", "p1b"):
            (coord / f"{label}.release").write_text("go\n", encoding="utf-8")
        await runtime.close()
