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
from typing import Any

import pytest

from refract.config import TargetConfig, TargetSelection
from refract.runner.drivers import DriverResult
from refract.runner.instructions import agy_session_dir
from refract.runner.planning import (
    execution_plan_data,
    resolve_execution_plan,
    target_execution_key,
)
from refract.runner.session_scope import (
    job_session_key,
    phase_session,
    plan_session,
    resolve_session_key,
)
from refract.runtime import Runtime
from refract.store import sessions
from tests.launchers import install_launcher
from tests.orchestration_helpers import FakeDrivers, register_project, repository
from tests.orchestration_helpers import config as make_config

PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]

_FAKE_CLAUDE_ARGV_SCRIPT = """import json
import re
import sys
from pathlib import Path

coord = Path(sys.argv[1])
argv = sys.argv[2:]
if "--version" in argv or "--help" in argv or "-h" in argv:
    sys.exit(0)
stdin_text = sys.stdin.read()
match = re.search(r"LABEL:([a-z0-9_-]+)", stdin_text + "\\n" + " ".join(argv))
if match is None:
    sys.exit(0)
label = match.group(1)
(coord / f"{label}.argv").write_text(json.dumps(argv), encoding="utf-8")
payload = {"type": "result", "subtype": "success", "result": f"ok:{label}", "session_id": f"sid-{label}"}
sys.stdout.write(json.dumps(payload) + "\\n")
sys.stdout.flush()
"""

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


def _create_board(runtime: Runtime, project_id: str, state: dict[str, Any] | None = None):
    """Create board `plan`; a `state` sets the board state keys that choose the phase session keys."""
    board = runtime.database.create_board(project_id, "plan", PHASES)
    if state is not None:
        board = runtime.database.write_board_state(board.id, board.revision, state=state)
    return board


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
    session_key: str | None = None,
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
        session_key=session_key,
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
    assert plan_session is sessions.plan_session
    assert resolve_session_key is sessions.resolve_session_key
    assert job_session_key is sessions.job_session_key


@pytest.mark.parametrize(
    ("phase", "state", "expected"),
    [
        (None, {}, None),
        (None, {"session": "fresh"}, None),
        (2, {"session": "fresh"}, "plan:phase:2"),
        (2, {"parallel": "workspaces"}, "plan:phase:2"),
        (2, {"parallel": "workspaces", "session": "long-lived"}, "plan:phase:2"),
        (2, {"wave": [1, 2]}, "plan:phase:2"),
        (3, {"wave": [1, 2]}, "plan:phase:*"),
        (2, {"wave": [2]}, "plan:phase:*"),
        (2, {"wave": []}, "plan:phase:*"),
        (2, {"session": "long-lived"}, "plan:phase:*"),
        (2, {"parallel": "wave"}, "plan:phase:*"),
        (2, {}, "plan:phase:*"),
    ],
    ids=[
        "unphased", "unphased-fresh", "fresh", "workspaces", "workspaces-overrides-long-lived", "multi-phase-wave",
        "phase-outside-wave", "single-phase-wave", "empty-wave", "long-lived", "parallel-wave", "missing-session",
    ],
)
def test_resolve_session_key_isolates_concurrent_or_fresh_phases_and_shares_the_plan_key_otherwise(
    phase: int | None, state: dict[str, Any], expected: str | None,
) -> None:
    assert resolve_session_key("plan", phase, state) == expected


@pytest.mark.parametrize(
    ("record", "expected"),
    [
        ({"session": "plan", "phase": 2, "session_key": "plan:phase:*"}, "plan:phase:*"),
        ({"session": "plan", "phase": 2, "session_key": None}, "plan:phase:2"),
        ({"session": "plan", "phase": None, "session_key": None}, "plan"),
    ],
    ids=["stored-key", "null-key-phase", "null-key-unphased"],
)
def test_job_session_key_reads_the_stored_key_and_falls_back_to_the_phase_session(
    record: dict[str, Any], expected: str,
) -> None:
    assert job_session_key(record) == expected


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
        board = _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"session": "fresh"})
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
        _create_board(runtime, project.id, {"wave": [1, 2]})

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


def _install_argv_cli(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """Put a fake `claude` on PATH that writes its argv to `<coord>/<label>.argv`; return `coord`."""
    coord = tmp_path / "coord"
    coord.mkdir()
    script = tmp_path / "fake_claude_argv.py"
    script.write_text(_FAKE_CLAUDE_ARGV_SCRIPT, encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "claude", script, [str(coord)])
    monkeypatch.setenv("PATH", os.pathsep.join([str(bin_dir), str(Path(sys.executable).parent), os.environ.get("PATH", "")]))
    return coord


@pytest.mark.asyncio
async def test_sequential_phase_jobs_of_a_board_without_session_key_resume_one_stored_worker_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    coord = _install_argv_cli(tmp_path, monkeypatch)
    target = TargetConfig(id="primary", backend="claude", max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,))
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        _create_board(runtime, project.id)
        target_key = target_execution_key(target)

        p1 = await runtime.submit(project.id, "worker", "LABEL:p1", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(p1.job_id, 60)).state == "succeeded"
        assert runtime.database.session(project.id, "plan:phase:*", "worker", target_key) == "sid-p1"

        p2 = await runtime.submit(project.id, "worker", "LABEL:p2", session="plan", phase=2, fresh=False)
        assert (await runtime.wait(p2.job_id, 60)).state == "succeeded"

        assert runtime.database.job_record(p1.job_id)["session_key"] == "plan:phase:*"
        assert runtime.database.job_record(p2.job_id)["session_key"] == "plan:phase:*"
        assert "sid-p1" not in json.loads((coord / "p1.argv").read_text(encoding="utf-8"))
        assert "sid-p1" in json.loads((coord / "p2.argv").read_text(encoding="utf-8"))
        assert runtime.database.session(project.id, "plan:phase:*", "worker", target_key) == "sid-p2"
        assert runtime.database.session(project.id, "plan:phase:1", "worker", target_key) == ""
        assert runtime.database.session(project.id, "plan:phase:2", "worker", target_key) == ""
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_phase_jobs_of_a_fresh_session_board_use_separate_phase_session_keys(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    coord = _install_argv_cli(tmp_path, monkeypatch)
    target = TargetConfig(id="primary", backend="claude", max_concurrency=4)
    runtime = _make_runtime(tmp_path, (target,))
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        _create_board(runtime, project.id, {"session": "fresh"})
        target_key = target_execution_key(target)

        p1 = await runtime.submit(project.id, "worker", "LABEL:p1", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(p1.job_id, 60)).state == "succeeded"
        p2 = await runtime.submit(project.id, "worker", "LABEL:p2", session="plan", phase=2, fresh=False)
        assert (await runtime.wait(p2.job_id, 60)).state == "succeeded"

        assert runtime.database.job_record(p1.job_id)["session_key"] == "plan:phase:1"
        assert runtime.database.job_record(p2.job_id)["session_key"] == "plan:phase:2"
        assert "sid-p1" not in json.loads((coord / "p2.argv").read_text(encoding="utf-8"))
        assert runtime.database.session(project.id, "plan:phase:1", "worker", target_key) == "sid-p1"
        assert runtime.database.session(project.id, "plan:phase:2", "worker", target_key) == "sid-p2"
        assert runtime.database.session(project.id, "plan:phase:*", "worker", target_key) == ""
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_from_job_copy_keeps_the_source_session_key_after_the_board_state_changes(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    seen: dict[str, str] = {}

    class RecordingDrivers(FakeDrivers):
        async def execute(self, *, prompt: str, session_id: str, **kwargs) -> DriverResult:
            seen[prompt] = session_id
            return DriverResult("SUCCESS", "sid-shared", "done", "", "")

    runtime.drivers = RecordingDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        board = _create_board(runtime, project.id)
        p1 = await runtime.submit(project.id, "worker", "p1", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(p1.job_id, 10)).state == "succeeded"
        runtime.database.write_board_state(board.id, board.revision, state={"session": "fresh"})

        copy = await runtime.submit_from_job(p1.job_id, project_id=project.id, target="primary")
        assert (await runtime.wait(copy.job_id, 10)).state == "succeeded"
        later = await runtime.submit(project.id, "worker", "later", session="plan", phase=1, fresh=False)
        assert (await runtime.wait(later.job_id, 10)).state == "succeeded"

        assert runtime.database.job_record(copy.job_id)["session_key"] == "plan:phase:*"
        assert runtime.database.job_record(later.job_id)["session_key"] == "plan:phase:1"
        assert seen["p1"] == "sid-shared"
        assert seen["later"] == ""
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_from_job_copy_of_a_job_without_a_stored_key_keeps_the_null_key_and_its_phase_session(
    tmp_path: Path,
) -> None:
    runtime = _make_runtime(tmp_path)
    runtime.drivers = FakeDrivers()
    await runtime.start()
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        board = _create_board(runtime, project.id)
        _create_queued_job(runtime, project.id, "j-old", board_id=board.id, phase=1)
        await runtime._enqueue_record("j-old")
        assert (await runtime.wait("j-old", 10)).state == "succeeded"

        copy = await runtime.submit_from_job("j-old", project_id=project.id, target="primary")
        record = runtime.database.job_record(copy.job_id)
        assert record["session_key"] is None
        assert job_session_key(record) == "plan:phase:1"
        assert (await runtime.wait(copy.job_id, 10)).state == "succeeded"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_enqueue_record_uses_the_stored_session_key_as_the_scheduler_key(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    try:
        project = register_project(runtime, str(repository(tmp_path)))
        board = _create_board(runtime, project.id)
        _create_queued_job(runtime, project.id, "j-p1", board_id=board.id, phase=1, session_key="plan:phase:*")
        _create_queued_job(runtime, project.id, "j-p2", board_id=board.id, phase=2, session_key="plan:phase:*")

        for job_id in ("j-p1", "j-p2"):
            await runtime._enqueue_record(job_id)

        assert runtime.scheduler._current["j-p1"].session_key == (project.id, "plan:phase:*", "worker")
        assert runtime.scheduler._current["j-p2"].session_key == (project.id, "plan:phase:*", "worker")
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_host_job_of_a_board_phase_stores_no_session_key(tmp_path: Path) -> None:
    runtime = _make_runtime(tmp_path)
    await runtime.start()
    try:
        root = repository(tmp_path)
        project = register_project(runtime, str(root))
        _create_board(runtime, project.id)

        job = await runtime.open_host_job(str(root), "plan", 1, "worker", "sonnet", "host prompt")

        assert runtime.database.job_record(job.id)["session_key"] is None
    finally:
        await runtime.close()
