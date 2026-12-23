"""Workspace manager: build from the base checkpoint, job working directory, removal, and recovery."""

from __future__ import annotations

import asyncio
import json
import shutil
import sys
import threading
import time
from pathlib import Path

import pytest
import pytest_asyncio

from refract.board_handoffs import capture_workspace, handoff
from refract.checkpoints import CheckpointPolicy, capture, load_manifest
from refract.config import TargetConfig
from refract.models import OrchestrationError
from refract.runner import workspaces as workspaces_module
from refract.runner.workspaces import WorkspaceManager
from refract.runtime import Runtime
from refract.store.database import Database
from tests.cli_stub import stub_cli
from tests.orchestration_helpers import config as make_config
from tests.orchestration_helpers import git, repository

pytestmark = pytest.mark.asyncio
POLICY = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=())


class Env:
    """A database, a project checkout with uncommitted files, and a board with phase 1 based on a checkpoint."""

    def __init__(self, tmp_path: Path, *, parallel: bool = True, database: Database | None = None) -> None:
        self.home = tmp_path / "home"
        self.home.mkdir(exist_ok=True)
        self.database = database or Database(self.home / "refract.db")
        self.root = repository(tmp_path).resolve()
        (self.root / ".gitignore").write_text("local/\n", encoding="utf-8")
        (self.root / "README.md").write_text("edited, not committed\n", encoding="utf-8")
        (self.root / "new.txt").write_text("untracked\n", encoding="utf-8")
        (self.root / ".env").write_text("TOKEN=secret\n", encoding="utf-8")
        (self.root / "local").mkdir()
        (self.root / "local" / "data.txt").write_text("ignored data\n", encoding="utf-8")
        self.project = self.database.upsert_project(project_id="p1", root=self.root.as_posix())
        phases = [{"number": number, "title": f"P{number}", "files": [], "depends_on": []} for number in (1, 2)]
        board = self.database.create_board(self.project.id, "plan", phases)
        if parallel:
            board = self.database.write_board_state(board.id, board.revision, state={"parallel": "workspaces"})
        self.store = self.home / "checkpoints" / self.project.id
        self.checkpoint = self.capture_base()
        board = self.database.update_phase(board.id, board.revision, 1, {"base_checkpoint": self.checkpoint})
        self.board_id = board.id

    def capture_base(self, policy: CheckpointPolicy = POLICY) -> str:
        captured = capture(self.root, self.store, policy)
        row = self.database.add_checkpoint(
            self.database.board(self.project.id, "plan").id, phase=1, label="base",
            manifest_sha=captured.manifest_sha, files=captured.files, bytes_=captured.bytes,
        )
        return row.id

    def use_base_with_a_large_file(self) -> None:
        """Capture a new phase 1 base in which `big.bin` is above max_file_bytes, so it has no stored content."""
        (self.root / "big.bin").write_bytes(b"x" * 5000)
        checkpoint = self.capture_base(CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1000, exclude=()))
        board = self.database.board_by_id(self.board_id)
        self.database.update_phase(board.id, board.revision, 1, {"base_checkpoint": checkpoint})

    def manager(self, **options: float) -> WorkspaceManager:
        return WorkspaceManager(self.database, self.home, **options)


@pytest.fixture
def env(tmp_path: Path):
    value = Env(tmp_path)
    yield value
    value.database.close()


# Task 1: prepare


async def test_prepare_builds_the_phase_base_without_secrets_or_ignored_files(env: Env) -> None:
    path = await env.manager().prepare(env.board_id, 1)
    assert path.parent == env.home / "ws"
    assert len(path.name) == 12 and int(path.name, 16) >= 0
    assert (path / "README.md").read_text(encoding="utf-8") == "edited, not committed\n"
    assert (path / "new.txt").read_text(encoding="utf-8") == "untracked\n"
    assert not (path / ".env").exists()
    assert not (path / "local").exists()
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "ready" and workspace.root == str(path)
    assert workspace.base_checkpoint == env.checkpoint
    assert (env.root / ".env").read_text(encoding="utf-8") == "TOKEN=secret\n"


async def test_a_ready_workspace_is_reused_and_keeps_the_worker_edits(env: Env) -> None:
    manager = env.manager()
    first = await manager.prepare(env.board_id, 1)
    (first / "worker-edit.txt").write_text("kept\n", encoding="utf-8")
    second = await manager.prepare(env.board_id, 1)
    assert second == first
    assert (first / "worker-edit.txt").read_text(encoding="utf-8") == "kept\n"


async def test_concurrent_prepares_of_one_phase_build_one_workspace(env: Env) -> None:
    manager = env.manager()
    paths = await asyncio.gather(*(manager.prepare(env.board_id, 1) for _ in range(3)))
    assert len(set(paths)) == 1
    assert len(env.database.workspaces()) == 1


async def test_a_base_with_a_file_above_max_file_bytes_fails_the_build_and_names_the_fix(env: Env) -> None:
    env.use_base_with_a_large_file()
    with pytest.raises(OrchestrationError) as caught:
        await env.manager().prepare(env.board_id, 1)
    assert caught.value.code == "invalid_state"
    assert "big.bin" in str(caught.value)
    assert "[checkpoint] exclude" in caught.value.next_action
    assert "max_file_bytes" in caught.value.next_action
    assert "capture a new phase base checkpoint" in caught.value.next_action
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "failed"


async def test_a_failed_workspace_is_built_again_at_the_same_path(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    real = workspaces_module.materialize
    calls: list[Path] = []

    def flaky(store: Path, manifest_sha: str, dest: Path) -> int:
        calls.append(dest)
        if len(calls) == 1:
            raise OSError("disk full")
        return real(store, manifest_sha, dest)

    monkeypatch.setattr(workspaces_module, "materialize", flaky)
    manager = env.manager()
    with pytest.raises(OrchestrationError, match="disk full") as caught:
        await manager.prepare(env.board_id, 1)
    assert caught.value.code == "invalid_state"
    failed = env.database.workspace(env.board_id, 1)
    assert failed is not None and failed.state == "failed"
    path = await manager.prepare(env.board_id, 1)
    assert str(path) == failed.root
    assert (path / "new.txt").is_file()
    assert env.database.workspace(env.board_id, 1).state == "ready"
    assert len(env.database.workspaces()) == 1


async def test_cancelling_a_build_marks_the_workspace_failed(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    real = workspaces_module.materialize
    started = threading.Event()

    def slow(store: Path, manifest_sha: str, dest: Path) -> int:
        started.set()
        time.sleep(0.5)
        return real(store, manifest_sha, dest)

    monkeypatch.setattr(workspaces_module, "materialize", slow)
    build = asyncio.create_task(env.manager().prepare(env.board_id, 1))
    # Cancel only after the build reached materialize, so a loaded machine cannot cancel an earlier step.
    deadline = time.monotonic() + 30
    while not started.is_set() and time.monotonic() < deadline:
        await asyncio.sleep(0.01)
    assert started.is_set()
    build.cancel()
    with pytest.raises(asyncio.CancelledError):
        await build
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "failed"


async def test_a_phase_without_a_base_checkpoint_is_refused(env: Env) -> None:
    with pytest.raises(Exception, match="base_checkpoint") as caught:
        await env.manager().prepare(env.board_id, 2)
    assert getattr(caught.value, "code", "") == "invalid_request"
    assert env.database.workspace(env.board_id, 2) is None


# Task 2: job working directory and admission

RESULT = json.dumps({"type": "result", "subtype": "success", "result": "worker finished", "session_id": "sess-ws"})


class Live:
    """A runtime with a claude fake CLI that records its working directory, and a board in the same database."""

    def __init__(self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, parallel: bool = True) -> None:
        self.record = tmp_path / "record.json"
        stub_cli(monkeypatch, tmp_path, "claude", [RESULT], record=self.record)
        self.runtime = Runtime(make_config(tmp_path / "home", (TargetConfig(id="primary", backend="claude"),)))
        self.env = Env(tmp_path, parallel=parallel, database=self.runtime.database)

    async def run(self, phase: int | None = 1, session: str = "plan"):
        sub = await self.runtime.submit(self.env.project.id, "worker", "do the work", session=session, phase=phase)
        return await self.runtime.wait(sub.job_id, 60)

    def recorded_cwd(self) -> Path:
        return Path(json.loads(self.record.read_text(encoding="utf-8"))["cwd"]).resolve()


@pytest_asyncio.fixture
async def live(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    value = Live(tmp_path, monkeypatch)
    await value.runtime.start()
    yield value
    await value.runtime.close()


async def test_a_phase_job_of_a_workspaces_board_runs_in_the_workspace(live: Live) -> None:
    job = await live.run()
    assert job.state == "succeeded", job.result.error
    root = live.runtime.database.job_record(job.id)["workspace_root"]
    workspace = live.runtime.database.workspace(live.env.board_id, 1)
    assert workspace is not None and workspace.state == "ready" and root == workspace.root
    assert live.recorded_cwd() == Path(root).resolve()
    assert live.recorded_cwd() != live.env.root
    assert (Path(root) / "new.txt").read_text(encoding="utf-8") == "untracked\n"
    assert not (Path(root) / ".env").exists()
    assert not (Path(root) / "local").exists()
    assert (live.env.root / ".env").is_file()


async def test_a_second_job_of_the_phase_keeps_the_workspace(live: Live) -> None:
    first = await live.run()
    second = await live.run()
    roots = {live.runtime.database.job_record(job.id)["workspace_root"] for job in (first, second)}
    assert len(roots) == 1 and None not in roots
    assert (Path(roots.pop()) / "new.txt").is_file()
    assert len(live.runtime.database.workspaces()) == 1


async def test_a_base_with_a_file_above_max_file_bytes_fails_the_job_before_any_worker_starts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    value = Live(tmp_path, monkeypatch)
    await value.runtime.start()
    try:
        value.env.use_base_with_a_large_file()
        job = await value.run()
        assert job.state == "failed"
        assert job.result.failure_kind == "request_fatal"
        assert "big.bin" in job.result.error
        workspace = value.runtime.database.workspace(value.env.board_id, 1)
        assert workspace is not None and workspace.state == "failed"
        # A capability probe may run the CLI; the worker never got the prompt.
        assert not value.record.exists() or "do the work" not in json.loads(value.record.read_text(encoding="utf-8"))["stdin"]
        assert value.runtime.database.job_record(job.id)["workspace_root"] is None
    finally:
        await value.runtime.close()


@pytest.mark.parametrize("phase", [None, 1])
async def test_jobs_without_a_phase_or_on_a_wave_board_run_in_the_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, phase: int | None,
) -> None:
    value = Live(tmp_path, monkeypatch, parallel=False)
    await value.runtime.start()
    try:
        job = await value.run(phase=phase, session="plan")
        assert job.state == "succeeded", job.result.error
        assert value.runtime.database.job_record(job.id)["workspace_root"] is None
        assert value.recorded_cwd() == value.env.root
        assert value.runtime.database.workspaces() == []
    finally:
        await value.runtime.close()


async def test_submit_refuses_a_phase_without_base_checkpoint_on_a_workspaces_board(live: Live) -> None:
    with pytest.raises(OrchestrationError, match="base_checkpoint") as caught:
        await live.run(phase=2)
    assert caught.value.code == "invalid_request"
    assert live.runtime.database.workspaces() == []


async def test_open_host_job_is_refused_on_a_workspaces_board(live: Live) -> None:
    with pytest.raises(OrchestrationError, match="workspaces") as caught:
        await live.runtime.open_host_job(live.env.root.as_posix(), "plan", 1, "worker", "model", "prompt")
    assert caught.value.code == "invalid_request"


async def test_open_host_job_and_unbased_submit_still_work_on_a_wave_board(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    value = Live(tmp_path, monkeypatch, parallel=False)
    await value.runtime.start()
    try:
        host = await value.runtime.open_host_job(value.env.root.as_posix(), "plan", 2, "worker", "model", "prompt")
        assert host.state == "running"
        job = await value.run(phase=2)
        assert job.state == "succeeded", job.result.error
    finally:
        await value.runtime.close()


# Task 3: remove and recover


async def _ready(env: Env, **options: float) -> tuple[WorkspaceManager, Path]:
    manager = env.manager(**{"remove_delay_s": 0.0, **options})
    return manager, await manager.prepare(env.board_id, 1)


async def test_remove_deletes_the_workspace_and_sets_removed(env: Env) -> None:
    manager, path = await _ready(env)
    (path / "ro.txt").write_text("read only\n", encoding="utf-8")
    (path / "ro.txt").chmod(0o444)
    assert manager.remove(env.board_id, 1) is True
    assert not path.exists()
    assert env.database.workspace(env.board_id, 1).state == "removed"
    assert manager.remove(env.board_id, 1) is True
    assert manager.remove(env.board_id, 2) is True


async def test_a_locked_file_sets_removing_and_a_later_removal_succeeds(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, path = await _ready(env, remove_retries=2)
    real = shutil.rmtree
    calls: list[Path] = []

    def locked(target, *args, **kwargs):
        calls.append(Path(target))
        raise PermissionError(13, "The process cannot access the file because it is being used by another process")

    monkeypatch.setattr(shutil, "rmtree", locked)
    assert manager.remove(env.board_id, 1) is False
    assert len(calls) == 3
    assert env.database.workspace(env.board_id, 1).state == "removing"
    assert path.is_dir()
    monkeypatch.setattr(shutil, "rmtree", real)
    assert manager.remove(env.board_id, 1) is True
    assert not path.exists()
    assert env.database.workspace(env.board_id, 1).state == "removed"


async def test_remove_retries_a_locked_file_before_it_gives_up(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, path = await _ready(env, remove_retries=3)
    real, calls = shutil.rmtree, []

    def flaky(target, *args, **kwargs):
        calls.append(target)
        if len(calls) < 3:
            raise PermissionError(13, "locked")
        return real(target, *args, **kwargs)

    monkeypatch.setattr(shutil, "rmtree", flaky)
    assert manager.remove(env.board_id, 1) is True
    assert len(calls) == 3 and not path.exists()


@pytest.mark.skipif(sys.platform != "win32", reason="Only Windows refuses to delete an open file")
async def test_an_open_file_blocks_removal_on_windows_until_it_closes(env: Env) -> None:
    manager, path = await _ready(env, remove_retries=1)
    with (path / "held.txt").open("w", encoding="utf-8"):
        assert manager.remove(env.board_id, 1) is False
        assert env.database.workspace(env.board_id, 1).state == "removing"
        assert path.is_dir()
    assert manager.remove(env.board_id, 1) is True
    assert not path.exists()


async def test_remove_never_deletes_a_root_outside_the_workspace_directory(env: Env) -> None:
    outside = env.home.parent / "not-a-workspace"
    outside.mkdir()
    (outside / "keep.txt").write_text("keep\n", encoding="utf-8")
    env.database.create_workspace(env.board_id, 1, str(outside), env.checkpoint)
    assert env.manager().remove(env.board_id, 1) is False
    assert (outside / "keep.txt").is_file()


async def test_recover_fails_unfinished_builds_and_finishes_blocked_removals(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, ready = await _ready(env)
    board = env.database.board_by_id(env.board_id)
    env.database.update_phase(board.id, board.revision, 2, {"base_checkpoint": env.checkpoint})
    half = env.home / "ws" / "abcdef012345"
    half.mkdir(parents=True)
    (half / "partial.txt").write_text("half built\n", encoding="utf-8")
    creating = env.database.create_workspace(env.board_id, 2, str(half), env.checkpoint)
    assert creating.state == "creating"
    manager.recover()
    assert not half.exists()
    assert env.database.workspace(env.board_id, 2).state == "failed"
    assert ready.is_dir() and env.database.workspace(env.board_id, 1).state == "ready"
    env.database.set_workspace_state(env.database.workspace(env.board_id, 1).id, "removing")
    real = shutil.rmtree
    monkeypatch.setattr(shutil, "rmtree", lambda *a, **k: (_ for _ in ()).throw(PermissionError(13, "locked")))
    manager.recover()
    assert env.database.workspace(env.board_id, 1).state == "removing" and ready.is_dir()
    monkeypatch.setattr(shutil, "rmtree", real)
    manager.recover()
    assert env.database.workspace(env.board_id, 1).state == "removed" and not ready.exists()


def _second_board(env: Env) -> str:
    """A second active board of the project, with a base checkpoint on phase 1."""
    board = env.database.create_board(
        env.project.id, "other", [{"number": 1, "title": "P1", "files": [], "depends_on": []}],
    )
    captured = capture(env.root, env.store, POLICY)
    row = env.database.add_checkpoint(
        board.id, phase=1, label="base", manifest_sha=captured.manifest_sha, files=captured.files, bytes_=captured.bytes,
    )
    env.database.update_phase(board.id, board.revision, 1, {"base_checkpoint": row.id})
    return board.id


async def test_recover_removes_the_workspaces_of_a_done_board_and_keeps_those_of_an_active_board(env: Env) -> None:
    manager = env.manager(remove_delay_s=0.0)
    other_id = _second_board(env)
    done_ready = await manager.prepare(env.board_id, 1)
    done_failed = env.home / "ws" / "abcdef012345"
    done_failed.mkdir(parents=True)
    (done_failed / "partial.txt").write_text("half built\n", encoding="utf-8")
    row = env.database.create_workspace(env.board_id, 2, str(done_failed), env.checkpoint)
    env.database.set_workspace_state(row.id, "failed")
    active = await manager.prepare(other_id, 1)
    board = env.database.board_by_id(env.board_id)
    env.database.write_board_state(board.id, board.revision, status="DONE")

    manager.recover()

    assert env.database.workspace(env.board_id, 1).state == "removed" and not done_ready.exists()
    assert env.database.workspace(env.board_id, 2).state == "removed" and not done_failed.exists()
    assert env.database.workspace(other_id, 1).state == "ready" and active.is_dir()


async def test_after_a_restart_a_creating_workspace_is_built_again_and_a_ready_one_keeps_its_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = Live(tmp_path, monkeypatch)
    await first.runtime.start()
    kept = await first.run(phase=1)
    assert kept.state == "succeeded", kept.result.error
    ready = first.runtime.database.workspace(first.env.board_id, 1)
    board = first.runtime.database.board_by_id(first.env.board_id)
    first.runtime.database.update_phase(board.id, board.revision, 2, {"base_checkpoint": first.env.checkpoint})
    half = first.runtime.config.home / "ws" / "0123456789ab"
    half.mkdir(parents=True)
    (half / "partial.txt").write_text("half built\n", encoding="utf-8")
    first.runtime.database.create_workspace(first.env.board_id, 2, str(half), first.env.checkpoint)
    config = first.runtime.config
    await first.runtime.close()

    second = Live.__new__(Live)
    second.record, second.env, second.runtime = first.record, first.env, Runtime(config)
    await second.runtime.start()
    try:
        assert not half.exists()
        assert second.runtime.database.workspace(first.env.board_id, 2).state == "failed"
        again = await second.run(phase=2)
        assert again.state == "succeeded", again.result.error
        rebuilt = second.runtime.database.workspace(first.env.board_id, 2)
        assert rebuilt.state == "ready" and rebuilt.root == str(half)
        assert (half / "new.txt").is_file()
        same = await second.run(phase=1)
        assert same.state == "succeeded", same.result.error
        assert second.runtime.database.job_record(same.id)["workspace_root"] == ready.root
        assert (Path(ready.root) / "new.txt").is_file()
    finally:
        await second.runtime.close()


# Review fixes: default-excluded paths of the base, and the base of a rebuilt workspace


def _base_with_a_tracked_build_file(env: Env) -> None:
    """Track build/config.py, which a capture outside Git skips, and make it part of the phase 1 base."""
    (env.root / "build").mkdir()
    (env.root / "build" / "config.py").write_bytes(b"MODE = 'base'\n")
    git(env.root, "add", "build/config.py")
    checkpoint = env.capture_base()
    board = env.database.board_by_id(env.board_id)
    env.database.update_phase(board.id, board.revision, 1, {"base_checkpoint": checkpoint})
    env.checkpoint = checkpoint


async def test_a_workspace_capture_keeps_the_base_files_under_a_default_excluded_directory(env: Env) -> None:
    _base_with_a_tracked_build_file(env)
    path = await env.manager().prepare(env.board_id, 1)
    assert (path / "build" / "config.py").read_bytes() == b"MODE = 'base'\n"
    (path / "build" / "config.py").write_bytes(b"MODE = 'worker'\n")
    (path / "build" / "new.py").write_bytes(b"NEW = 1\n")
    (path / "other").mkdir()
    (path / "other" / "dist").mkdir()
    (path / "other" / "dist" / "skipped.py").write_text("not in the base\n", encoding="utf-8")
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None
    captured = await capture_workspace(env.database, workspace, env.store, POLICY)
    entries = load_manifest(env.store, captured.manifest_sha)
    assert {"build/config.py", "build/new.py"} <= set(entries)
    assert "other/dist/skipped.py" not in entries
    stored = (env.store / "objects" / entries["build/config.py"]["sha256"][:2] / entries["build/config.py"]["sha256"]).read_bytes()
    assert stored == b"MODE = 'worker'\n"


async def test_a_handoff_holds_the_edited_base_files_under_a_default_excluded_directory(live: Live) -> None:
    _base_with_a_tracked_build_file(live.env)
    first = await live.run()
    assert first.state == "succeeded", first.result.error
    workspace = live.runtime.database.workspace(live.env.board_id, 1)
    assert workspace is not None
    (Path(workspace.root) / "build" / "config.py").write_bytes(b"MODE = 'worker'\n")
    (Path(workspace.root) / "build" / "new.py").write_bytes(b"NEW = 1\n")
    board = live.runtime.database.board_by_id(live.env.board_id)
    live.runtime.database.set_claims(board.id, board.revision, {1: ["build"]}, casefold=False)
    board = live.runtime.database.board_by_id(live.env.board_id)
    result = await handoff(live.runtime.database, board, 1, POLICY, job_id=first.id)
    entries = load_manifest(live.env.store, result.checkpoint.manifest_sha)
    assert sorted(entries) == ["build/config.py", "build/new.py"]
    assert result.outside_claims == ()


async def test_a_rebuilt_workspace_records_the_new_base_checkpoint(env: Env) -> None:
    manager = env.manager()
    await manager.prepare(env.board_id, 1)
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.base_checkpoint == env.checkpoint
    env.database.set_workspace_state(workspace.id, "failed")
    (env.root / "later.txt").write_text("in the new base\n", encoding="utf-8")
    newer = env.capture_base()
    board = env.database.board_by_id(env.board_id)
    env.database.update_phase(board.id, board.revision, 1, {"base_checkpoint": newer})
    path = await manager.prepare(env.board_id, 1)
    rebuilt = env.database.workspace(env.board_id, 1)
    assert rebuilt is not None and rebuilt.state == "ready"
    assert rebuilt.id == workspace.id
    assert rebuilt.base_checkpoint == newer
    assert newer != env.checkpoint
    assert (path / "later.txt").is_file()
