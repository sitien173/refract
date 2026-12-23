"""Workspace manager: build, setup commands, job working directory, removal, and recovery."""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from collections.abc import Sequence
from dataclasses import replace
from pathlib import Path

import pytest
import pytest_asyncio

from refract.checkpoints import CheckpointPolicy, capture
from refract.config import TargetConfig
from refract.config.workspace_setup import SetupCommand, WorkspaceSetup
from refract.models import OrchestrationError
from refract.runner.workspaces import WorkspaceManager, WorkspaceSetupError
from refract.runtime import Runtime
from refract.store.database import Database
from tests.cli_stub import stub_cli
from tests.orchestration_helpers import config as make_config
from tests.orchestration_helpers import repository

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

    def capture_base(self) -> str:
        captured = capture(self.root, self.store, POLICY)
        row = self.database.add_checkpoint(
            self.database.board(self.project.id, "plan").id, phase=1, label="base",
            manifest_sha=captured.manifest_sha, files=captured.files, bytes_=captured.bytes,
        )
        return row.id

    def manager(self, *setups: WorkspaceSetup, **options: float) -> WorkspaceManager:
        def setup_for(_root: Path) -> Sequence[WorkspaceSetup]:
            return setups

        return WorkspaceManager(self.database, self.home, setup_for, **options)

    def setup(self, *commands: Sequence[str], copy: Sequence[str] = (), timeout_s: int = 60, root: Path | None = None) -> WorkspaceSetup:
        return WorkspaceSetup(
            root=(root or self.root).as_posix(), copy=tuple(copy),
            commands=tuple(SetupCommand(cwd=".", argv=tuple(argv)) for argv in commands), timeout_s=timeout_s,
        )


def py(code: str) -> list[str]:
    return [sys.executable, "-c", code]


APPEND = "from pathlib import Path; Path('setup-runs.txt').open('a').write('{}\\n')"


@pytest.fixture
def env(tmp_path: Path):
    value = Env(tmp_path)
    yield value
    value.database.close()


# Task 1: prepare


async def test_prepare_builds_the_phase_base_without_secrets_and_runs_each_command_once(env: Env) -> None:
    manager = env.manager(env.setup(py(APPEND.format("one")), py(APPEND.format("two"))))
    path = await manager.prepare(env.board_id, 1, env.root)
    assert path.parent == env.home / "ws"
    assert len(path.name) == 12 and int(path.name, 16) >= 0
    assert (path / "README.md").read_text(encoding="utf-8") == "edited, not committed\n"
    assert (path / "new.txt").read_text(encoding="utf-8") == "untracked\n"
    assert not (path / ".env").exists()
    assert not (path / "local").exists()
    assert (path / "setup-runs.txt").read_text(encoding="utf-8").split() == ["one", "two"]
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "ready" and workspace.root == str(path)
    assert workspace.base_checkpoint == env.checkpoint


async def test_prepare_copies_only_the_configured_paths_from_the_checkout(env: Env) -> None:
    manager = env.manager(env.setup(copy=[".env", "local"]))
    path = await manager.prepare(env.board_id, 1, env.root)
    assert path != env.root
    assert (path / ".env").read_text(encoding="utf-8") == "TOKEN=secret\n"
    assert (path / "local" / "data.txt").read_text(encoding="utf-8") == "ignored data\n"
    assert (env.root / ".env").read_text(encoding="utf-8") == "TOKEN=secret\n"


async def test_a_ready_workspace_is_reused_and_its_commands_do_not_run_again(env: Env) -> None:
    manager = env.manager(env.setup(py(APPEND.format("once"))))
    first = await manager.prepare(env.board_id, 1, env.root)
    (first / "worker-edit.txt").write_text("kept\n", encoding="utf-8")
    second = await manager.prepare(env.board_id, 1, env.root)
    assert second == first
    assert (first / "worker-edit.txt").read_text(encoding="utf-8") == "kept\n"
    assert (first / "setup-runs.txt").read_text(encoding="utf-8").split() == ["once"]


async def test_concurrent_prepares_of_one_phase_build_one_workspace(env: Env) -> None:
    manager = env.manager(env.setup(py(APPEND.format("once"))))
    paths = await asyncio.gather(*(manager.prepare(env.board_id, 1, env.root) for _ in range(3)))
    assert len(set(paths)) == 1
    assert (paths[0] / "setup-runs.txt").read_text(encoding="utf-8").split() == ["once"]


async def test_setup_entries_match_the_project_root_after_normalization(env: Env) -> None:
    other = env.setup(py(APPEND.format("other")), root=env.root.parent / "elsewhere")
    spelled = env.setup(py(APPEND.format("mine")), root=env.root / "." / ".." / env.root.name)
    manager = env.manager(other, spelled)
    path = await manager.prepare(env.board_id, 1, env.root)
    assert (path / "setup-runs.txt").read_text(encoding="utf-8").split() == ["mine"]


async def test_a_phase_without_a_setup_entry_is_built_from_the_checkpoint_alone(env: Env) -> None:
    path = await env.manager().prepare(env.board_id, 1, env.root)
    assert (path / "new.txt").is_file()
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "ready"


async def test_a_failing_command_fails_the_build_and_names_command_code_and_log(env: Env) -> None:
    failing = py("import sys; print('boom output'); sys.exit(3)")
    skipped = py(APPEND.format("never"))
    manager = env.manager(env.setup(py(APPEND.format("first")), failing, skipped))
    with pytest.raises(WorkspaceSetupError) as caught:
        await manager.prepare(env.board_id, 1, env.root)
    error = caught.value
    assert error.command == tuple(failing)
    assert error.exit_code == 3
    assert error.log_path.is_file() and error.log_path.parent == env.home / "ws"
    assert "boom output" in error.log_path.read_text(encoding="utf-8")
    assert str(error.log_path) in str(error) and "3" in str(error) and failing[0] in str(error)
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "failed"
    assert (Path(workspace.root) / "setup-runs.txt").read_text(encoding="utf-8").split() == ["first"]


async def test_a_command_over_its_timeout_is_stopped_and_fails_the_build(env: Env) -> None:
    slow = py("import time; time.sleep(60)")
    manager = env.manager(env.setup(slow, timeout_s=1))
    started = time.monotonic()
    with pytest.raises(WorkspaceSetupError) as caught:
        await manager.prepare(env.board_id, 1, env.root)
    assert time.monotonic() - started < 30
    assert caught.value.command == tuple(slow)
    assert caught.value.exit_code is None
    assert "timed out" in str(caught.value)
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "failed"


async def test_a_cancel_event_stops_a_running_command_and_fails_the_build(env: Env) -> None:
    cancel = threading.Event()
    manager = env.manager(env.setup(py("import time; time.sleep(60)")))
    build = asyncio.create_task(manager.prepare(env.board_id, 1, env.root, cancel))
    await asyncio.sleep(1.0)
    started = time.monotonic()
    cancel.set()
    with pytest.raises(OrchestrationError) as caught:
        await asyncio.wait_for(build, 30)
    assert time.monotonic() - started < 15
    assert "was cancelled" in str(caught.value)
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "failed"


def _files(root: Path, files: dict[str, str]) -> Path:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return root


def _link_dir(link: Path, target: Path) -> None:
    """A directory symlink on POSIX, and a junction on Windows, which needs no privilege."""
    if os.name != "nt":
        link.symlink_to(target, target_is_directory=True)
    else:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], check=True, capture_output=True)


async def test_the_copy_replaces_a_linked_destination_and_leaves_its_target_alone(tmp_path: Path) -> None:
    checkout = _files(tmp_path / "checkout", {"cache/a.txt": "new\n", "deps/sub/b.txt": "new\n"})
    outside = _files(tmp_path / "outside", {"a.txt": "keep\n", "b.txt": "keep\n"})
    workspace = tmp_path / "workspace"
    (workspace / "deps").mkdir(parents=True)
    _link_dir(workspace / "cache", outside)
    _link_dir(workspace / "deps" / "sub", outside)
    WorkspaceManager._copy(checkout, workspace, ["cache", "deps"])
    for path in (workspace / "cache", workspace / "deps" / "sub"):
        assert not path.is_symlink() and not os.path.isjunction(path)
    assert (workspace / "cache" / "a.txt").read_text(encoding="utf-8") == "new\n"
    assert (workspace / "deps" / "sub" / "b.txt").read_text(encoding="utf-8") == "new\n"
    assert sorted(path.name for path in outside.iterdir()) == ["a.txt", "b.txt"]
    assert (outside / "a.txt").read_text(encoding="utf-8") == "keep\n"
    assert (outside / "b.txt").read_text(encoding="utf-8") == "keep\n"


async def test_the_copy_refuses_a_path_under_a_linked_workspace_directory(tmp_path: Path) -> None:
    checkout = _files(tmp_path / "checkout", {"vendor/lib/c.txt": "new\n"})
    outside = _files(tmp_path / "outside", {"lib/c.txt": "keep\n"})
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    _link_dir(workspace / "vendor", outside)
    with pytest.raises(OSError, match="under a symlink or junction: vendor"):
        WorkspaceManager._copy(checkout, workspace, ["vendor/lib"])
    assert (outside / "lib" / "c.txt").read_text(encoding="utf-8") == "keep\n"


async def test_a_command_that_does_not_exist_fails_the_build_with_a_log(env: Env) -> None:
    manager = env.manager(env.setup(["refract-no-such-command-xyz", "install"]))
    with pytest.raises(WorkspaceSetupError) as caught:
        await manager.prepare(env.board_id, 1, env.root)
    assert caught.value.exit_code is None
    assert "not found" in str(caught.value)
    assert env.database.workspace(env.board_id, 1).state == "failed"


async def test_a_failed_workspace_is_built_again_at_the_same_path_after_the_fix(env: Env) -> None:
    broken = env.manager(env.setup(py("import sys; sys.exit(1)")))
    with pytest.raises(WorkspaceSetupError):
        await broken.prepare(env.board_id, 1, env.root)
    failed = env.database.workspace(env.board_id, 1)
    assert failed is not None
    fixed = env.manager(env.setup(py(APPEND.format("fixed"))))
    path = await fixed.prepare(env.board_id, 1, env.root)
    assert str(path) == failed.root
    assert (path / "setup-runs.txt").read_text(encoding="utf-8").split() == ["fixed"]
    assert env.database.workspace(env.board_id, 1).state == "ready"
    assert len(env.database.workspaces()) == 1


async def test_a_phase_without_a_base_checkpoint_is_refused(env: Env) -> None:
    with pytest.raises(Exception, match="base_checkpoint") as caught:
        await env.manager().prepare(env.board_id, 2, env.root)
    assert getattr(caught.value, "code", "") == "invalid_request"
    assert env.database.workspace(env.board_id, 2) is None


# Task 2: job working directory and admission

RESULT = json.dumps({"type": "result", "subtype": "success", "result": "worker finished", "session_id": "sess-ws"})


class Live:
    """A runtime with a claude fake CLI that records its working directory, and a board in the same database."""

    def __init__(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, commands: Sequence[Sequence[str]] = (), *, parallel: bool = True,
    ) -> None:
        self.record = tmp_path / "record.json"
        stub_cli(monkeypatch, tmp_path, "claude", [RESULT], record=self.record)
        root = (tmp_path / "project").resolve()
        entry = WorkspaceSetup(
            root=root.as_posix(), commands=tuple(SetupCommand(cwd=".", argv=tuple(argv)) for argv in commands), timeout_s=60,
        )
        base = make_config(tmp_path / "home", (TargetConfig(id="primary", backend="claude"),))
        self.runtime = Runtime(replace(base, workspace_setup=(entry,) if commands else ()))
        self.env = Env(tmp_path, parallel=parallel, database=self.runtime.database)

    async def run(self, phase: int | None = 1, session: str = "plan"):
        sub = await self.runtime.submit(self.env.project.id, "worker", "do the work", session=session, phase=phase)
        return await self.runtime.wait(sub.job_id, 60)

    def recorded_cwd(self) -> Path:
        return Path(json.loads(self.record.read_text(encoding="utf-8"))["cwd"]).resolve()


@pytest_asyncio.fixture
async def live(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    value = Live(tmp_path, monkeypatch, [py(APPEND.format("setup"))])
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
    assert (Path(root) / "setup-runs.txt").read_text(encoding="utf-8").split() == ["setup"]
    assert not (live.env.root / "setup-runs.txt").exists()


async def test_a_second_job_of_the_phase_keeps_the_workspace_and_skips_setup(live: Live) -> None:
    first = await live.run()
    second = await live.run()
    roots = {live.runtime.database.job_record(job.id)["workspace_root"] for job in (first, second)}
    assert len(roots) == 1 and None not in roots
    assert (Path(roots.pop()) / "setup-runs.txt").read_text(encoding="utf-8").split() == ["setup"]


async def test_a_failed_setup_fails_the_job_before_any_worker_starts(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    failing = py("import sys; print('install broke'); sys.exit(7)")
    value = Live(tmp_path, monkeypatch, [failing])
    await value.runtime.start()
    try:
        job = await value.run()
        assert job.state == "failed"
        assert job.result.failure_kind == "request_fatal"
        workspace = value.runtime.database.workspace(value.env.board_id, 1)
        assert workspace is not None and workspace.state == "failed"
        log_path = Path(workspace.root).with_name(Path(workspace.root).name + ".setup.log")
        assert failing[0] in job.result.error and "7" in job.result.error and str(log_path) in job.result.error
        assert "install broke" in log_path.read_text(encoding="utf-8")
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
    return manager, await manager.prepare(env.board_id, 1, env.root)


async def test_remove_deletes_the_workspace_and_its_log_and_sets_removed(env: Env) -> None:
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


async def test_after_a_restart_a_creating_workspace_is_built_again_and_a_ready_one_keeps_its_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = Live(tmp_path, monkeypatch, [py(APPEND.format("setup"))])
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
        assert (half / "setup-runs.txt").read_text(encoding="utf-8").split() == ["setup"]
        same = await second.run(phase=1)
        assert same.state == "succeeded", same.result.error
        assert second.runtime.database.job_record(same.id)["workspace_root"] == ready.root
        assert (Path(ready.root) / "setup-runs.txt").read_text(encoding="utf-8").split() == ["setup"]
    finally:
        await second.runtime.close()
