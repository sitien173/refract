"""Unit tests for repository/worktree mapping and its background refresher."""

from __future__ import annotations

import asyncio
import os
import subprocess
import threading
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.repos import (
    GIT_TIMEOUT_S,
    REMOVED_WORKTREES_GROUP,
    RepoInfo,
    RepoMap,
    RepoRefresher,
    WorktreeEntry,
    parse_worktree_porcelain,
)
from refract.api.http.routes import register_dashboard_routes
from refract.store.database import Database
from tests.test_dashboard_api import api_request


def _norm(path: Path) -> str:
    return path.resolve().as_posix()


def _completed(stdout: str = "", returncode: int = 0) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(
        args=["git"],
        returncode=returncode,
        stdout=stdout,
        stderr="",
    )


def test_parse_worktree_porcelain_handles_branches_detached_bare_prunable_and_crlf() -> None:
    porcelain = (
        "worktree /repos/my app\r\n"
        "HEAD 1111111111111111111111111111111111111111\r\n"
        "branch refs/heads/main\r\n"
        "\r\n"
        "worktree /repos/my app/.claude/worktrees/feat\r\n"
        "HEAD 2222222222222222222222222222222222222222\r\n"
        "branch refs/heads/feat/sub-branch\r\n"
        "locked reason with spaces\r\n"
        "\r\n"
        "worktree /repos/detached\r\n"
        "HEAD 3333333333333333333333333333333333333333\r\n"
        "detached\r\n"
        "\r\n"
        "worktree /repos/gone\r\n"
        "HEAD 4444444444444444444444444444444444444444\r\n"
        "branch refs/heads/old\r\n"
        "prunable gitdir file points to non-existent location\r\n"
    )
    entries = parse_worktree_porcelain(porcelain)
    assert entries == [
        WorktreeEntry(path="/repos/my app", branch="main", prunable=False),
        WorktreeEntry(
            path="/repos/my app/.claude/worktrees/feat",
            branch="feat/sub-branch",
            prunable=False,
        ),
        WorktreeEntry(path="/repos/detached", branch="", prunable=False),
        WorktreeEntry(path="/repos/gone", branch="old", prunable=True),
    ]

    bare_porcelain = (
        "worktree /repos/bare.git\n"
        "bare\n"
        "\n"
        "worktree /repos/wt-main\n"
        "HEAD 5555555555555555555555555555555555555555\n"
        "branch refs/heads/main\n"
    )
    assert parse_worktree_porcelain(bare_porcelain) == [
        WorktreeEntry(path="/repos/bare.git", branch="", prunable=False),
        WorktreeEntry(path="/repos/wt-main", branch="main", prunable=False),
    ]
    assert parse_worktree_porcelain("") == []


def test_repo_map_normal_repo_and_subprocess_safety(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    calls: list[tuple[Any, dict[str, Any]]] = []

    def fake_run(argv: Any, **kwargs: Any) -> subprocess.CompletedProcess[str]:
        calls.append((argv, kwargs))
        return _completed(
            f"worktree {_norm(repo)}\nHEAD aaa\nbranch refs/heads/main\n"
        )

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    assert repo_map.lookup(str(repo)) is None

    repo_map.refresh([str(repo)])
    assert repo_map.lookup(str(repo)) == RepoInfo(
        repo_root=_norm(repo),
        branch="main",
        removed=False,
    )
    assert len(calls) == 1
    argv, kwargs = calls[0]
    assert argv == ["git", "-C", _norm(repo), "worktree", "list", "--porcelain"]
    assert kwargs.get("shell") is False
    assert kwargs.get("timeout") == GIT_TIMEOUT_S


def test_repo_map_linked_worktrees_query_git_once_per_repo(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    main = tmp_path / "repo"
    wt1 = main / ".claude" / "worktrees" / "wt1"
    wt2 = tmp_path / "external-wt2"
    main.mkdir()
    wt1.mkdir(parents=True)
    wt2.mkdir()
    calls: list[list[str]] = []

    porcelain = (
        f"worktree {_norm(main)}\nHEAD 111\nbranch refs/heads/main\n\n"
        f"worktree {_norm(wt1)}\nHEAD 222\nbranch refs/heads/feat/a\n\n"
        f"worktree {_norm(wt2)}\nHEAD 333\ndetached\n"
    )

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return _completed(porcelain)

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    # Linked worktree appears first; git still reports main as the first entry and runs once.
    repo_map.refresh([str(wt1), str(main), str(wt2)])

    assert len(calls) == 1
    assert repo_map.lookup(str(main)) == RepoInfo(repo_root=_norm(main), branch="main", removed=False)
    assert repo_map.lookup(str(wt1)) == RepoInfo(repo_root=_norm(main), branch="feat/a", removed=False)
    assert repo_map.lookup(str(wt2)) == RepoInfo(repo_root=_norm(main), branch="", removed=False)


def test_repo_map_bare_repository(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    bare = tmp_path / "project.git"
    wt_a = tmp_path / "wt-a"
    wt_b = tmp_path / "wt-b"
    bare.mkdir()
    wt_a.mkdir()
    wt_b.mkdir()
    calls: list[list[str]] = []

    porcelain = (
        f"worktree {_norm(bare)}\nbare\n\n"
        f"worktree {_norm(wt_a)}\nHEAD 111\nbranch refs/heads/main\n\n"
        f"worktree {_norm(wt_b)}\nHEAD 222\nbranch refs/heads/dev\n"
    )

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        return _completed(porcelain)

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    repo_map.refresh([str(wt_a), str(wt_b), str(bare)])

    assert len(calls) == 1
    assert repo_map.lookup(str(bare)) == RepoInfo(repo_root=_norm(bare), branch="", removed=False)
    assert repo_map.lookup(str(wt_a)) == RepoInfo(repo_root=_norm(bare), branch="main", removed=False)
    assert repo_map.lookup(str(wt_b)) == RepoInfo(repo_root=_norm(bare), branch="dev", removed=False)


def test_repo_map_submodule_keeps_own_repo_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    parent = tmp_path / "parent"
    sub = parent / "libs" / "sub"
    parent.mkdir()
    sub.mkdir(parents=True)
    calls: list[str] = []

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        cwd = argv[2]
        calls.append(cwd)
        if cwd == _norm(parent):
            return _completed(f"worktree {_norm(parent)}\nHEAD 111\nbranch refs/heads/main\n")
        if cwd == _norm(sub):
            return _completed(f"worktree {_norm(sub)}\nHEAD 222\nbranch refs/heads/sub-main\n")
        return _completed("", returncode=128)

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    repo_map.refresh([str(parent), str(sub)])

    assert len(calls) == 2
    assert repo_map.lookup(str(parent)) == RepoInfo(repo_root=_norm(parent), branch="main", removed=False)
    assert repo_map.lookup(str(sub)) == RepoInfo(repo_root=_norm(sub), branch="sub-main", removed=False)


def test_repo_map_missing_paths_component_containment_deepest_match_prunable_and_sentinel(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    sub = repo / "sub"
    repo.mkdir()
    sub.mkdir()
    missing_in_repo = repo / ".claude" / "worktrees" / "gone"
    missing_in_sub = sub / ".claude" / "worktrees" / "sub-gone"
    missing_prefix_sibling = tmp_path / "repo2"
    missing_prefix_child = tmp_path / "repo2" / "wt"
    missing_prunable_outside = tmp_path / "outside-prunable"
    missing_orphan = tmp_path / "orphan"
    calls: list[str] = []

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        cwd = argv[2]
        calls.append(cwd)
        if cwd == _norm(repo):
            return _completed(
                f"worktree {_norm(repo)}\nHEAD 111\nbranch refs/heads/main\n\n"
                f"worktree {_norm(missing_prunable_outside)}\nHEAD 222\n"
                "branch refs/heads/old-feat\nprunable gitdir file points to non-existent location\n"
            )
        if cwd == _norm(sub):
            return _completed(f"worktree {_norm(sub)}\nHEAD 333\nbranch refs/heads/sub-dev\n")
        return _completed("", returncode=128)

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    repo_map.refresh([
        str(repo),
        str(sub),
        str(missing_in_repo),
        str(missing_in_sub),
        str(missing_prefix_sibling),
        str(missing_prefix_child),
        str(missing_prunable_outside),
        str(missing_orphan),
    ])

    # Git is never called for missing directories.
    assert set(calls) == {_norm(repo), _norm(sub)}
    # Contained in repo.
    assert repo_map.lookup(str(missing_in_repo)) == RepoInfo(
        repo_root=_norm(repo), branch="", removed=True
    )
    # Deepest containing known root (sub) wins over repo.
    assert repo_map.lookup(str(missing_in_sub)) == RepoInfo(
        repo_root=_norm(sub), branch="", removed=True
    )
    # /a/repo2 and /a/repo2/wt must never match /a/repo by string prefix.
    assert repo_map.lookup(str(missing_prefix_sibling)) == RepoInfo(
        repo_root=REMOVED_WORKTREES_GROUP, branch="", removed=True
    )
    assert repo_map.lookup(str(missing_prefix_child)) == RepoInfo(
        repo_root=REMOVED_WORKTREES_GROUP, branch="", removed=True
    )
    # Prunable worktree outside repo still maps to repo and keeps its branch.
    assert repo_map.lookup(str(missing_prunable_outside)) == RepoInfo(
        repo_root=_norm(repo), branch="old-feat", removed=True
    )
    # Uncontained missing root goes to the sentinel group.
    assert repo_map.lookup(str(missing_orphan)) == RepoInfo(
        repo_root=REMOVED_WORKTREES_GROUP, branch="", removed=True
    )


def test_repo_map_case_normalized_lookup_and_containment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "MyRepo"
    repo.mkdir()
    missing_wt = tmp_path / "myrepo" / ".claude" / "worktrees" / "w1"

    monkeypatch.setattr(os.path, "normcase", str.lower)
    monkeypatch.setattr(
        subprocess,
        "run",
        lambda argv, **kwargs: _completed(
            f"worktree {_norm(repo)}\nHEAD 111\nbranch refs/heads/main\n"
        ),
    )

    repo_map = RepoMap()
    repo_map.refresh([str(repo), str(missing_wt)])

    assert repo_map.lookup(str(repo).lower()) == RepoInfo(
        repo_root=_norm(repo), branch="main", removed=False
    )
    assert repo_map.lookup(str(missing_wt)) == RepoInfo(
        repo_root=_norm(repo), branch="", removed=True
    )


@pytest.mark.parametrize(
    "effect",
    [
        pytest.param(FileNotFoundError("git not found"), id="git-missing"),
        pytest.param(subprocess.TimeoutExpired(cmd=["git"], timeout=10), id="git-timeout"),
        pytest.param(_completed("", returncode=128), id="git-nonzero"),
    ],
)
def test_repo_map_git_failures_fall_back_to_own_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, effect: Any
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        if isinstance(effect, BaseException):
            raise effect
        return effect

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    repo_map.refresh([str(repo)])

    assert repo_map.lookup(str(repo)) == RepoInfo(
        repo_root=_norm(repo), branch="", removed=False
    )


@pytest.mark.asyncio
async def test_repo_refresher_runs_in_thread_and_wakes_on_signal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    roots: list[str] = []
    loop_thread_id = threading.get_ident()
    seen_thread_ids: list[int] = []
    refreshed = asyncio.Event()
    loop = asyncio.get_running_loop()

    def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        seen_thread_ids.append(threading.get_ident())
        loop.call_soon_threadsafe(refreshed.set)
        return _completed(f"worktree {_norm(repo)}\nHEAD 111\nbranch refs/heads/main\n")

    monkeypatch.setattr(subprocess, "run", fake_run)
    repo_map = RepoMap()
    refresher = RepoRefresher(repo_map, lambda: list(roots), interval_s=60.0)
    refresher.start()
    try:
        assert refresher.task is not None
        assert not refresher.task.done()
        await asyncio.sleep(0.02)
        assert seen_thread_ids == []

        roots.append(str(repo))
        # Signal from a worker thread, matching how sync HTTP handlers run via run_sync.
        await asyncio.to_thread(refresher.signal)
        await asyncio.wait_for(refreshed.wait(), timeout=2.0)

        # Wait briefly for the post-subprocess atomic map swap to complete.
        deadline = loop.time() + 2.0
        while repo_map.lookup(str(repo)) is None and loop.time() < deadline:
            await asyncio.sleep(0.01)

        assert repo_map.lookup(str(repo)) == RepoInfo(
            repo_root=_norm(repo), branch="main", removed=False
        )
        assert seen_thread_ids
        assert all(tid != loop_thread_id for tid in seen_thread_ids)
    finally:
        await refresher.stop()
    assert refresher.task is None


@pytest.mark.asyncio
async def test_repo_refresher_periodic_interval_refreshes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    roots: list[str] = []
    loop = asyncio.get_running_loop()

    monkeypatch.setattr(
        subprocess,
        "run",
        lambda argv, **kwargs: _completed(
            f"worktree {_norm(repo)}\nHEAD 111\nbranch refs/heads/periodic\n"
        ),
    )

    repo_map = RepoMap()
    refresher = RepoRefresher(repo_map, lambda: list(roots), interval_s=0.05)
    refresher.start()
    try:
        await asyncio.sleep(0.02)
        roots.append(str(repo))
        deadline = loop.time() + 2.0
        while repo_map.lookup(str(repo)) is None and loop.time() < deadline:
            await asyncio.sleep(0.02)
        assert repo_map.lookup(str(repo)) == RepoInfo(
            repo_root=_norm(repo), branch="periodic", removed=False
        )
    finally:
        await refresher.stop()


@pytest.mark.asyncio
async def test_jobs_request_never_calls_subprocess_and_signals_refresher_on_unmapped_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        repo = tmp_path / "repo"
        repo.mkdir()
        project = db.upsert_project(project_id="p1", root=_norm(repo))
        db.create_job(
            job_id="j1",
            project_id=project.id,
            agent="worker",
            profile="base",
            prompt="hello",
            plan_json="{}",
            session="s1",
        )

        def fail_subprocess(*args: Any, **kwargs: Any) -> Any:
            raise AssertionError("subprocess.run must never be called in a request handler")

        monkeypatch.setattr(subprocess, "run", fail_subprocess)

        signals = 0

        class SpyRefresher:
            def signal(self) -> None:
                nonlocal signals
                signals += 1

        state = DashboardState(runtime=SimpleNamespace(database=db))
        state.repo_refresher = SpyRefresher()  # type: ignore[assignment]
        app = Starlette(routes=register_dashboard_routes(state))

        status, body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
        assert status == 200
        assert len(body["jobs"]) == 1
        assert signals == 1

        # Once the root is mapped, subsequent requests do not signal again.
        monkeypatch.setattr(
            subprocess,
            "run",
            lambda argv, **kwargs: _completed(
                f"worktree {_norm(repo)}\nHEAD 111\nbranch refs/heads/main\n"
            ),
        )
        state.repos.refresh([_norm(repo)])
        monkeypatch.setattr(subprocess, "run", fail_subprocess)

        status, _, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
        assert status == 200
        assert signals == 1
    finally:
        db.close()


@pytest.mark.asyncio
async def test_create_application_lifespan_starts_and_cancels_repo_refresher(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from refract.api.mcp import app as server_app
    from tests.orchestration_helpers import config as make_config

    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    application = server_app.create_application(
        make_config(tmp_path / "home"), host="127.0.0.1", port=9351
    )
    state: DashboardState = application.state.refract_dashboard
    assert state.repo_refresher is None

    async with application.router.lifespan_context(application):
        refresher = state.repo_refresher
        assert refresher is not None
        task = refresher.task
        assert task is not None
        assert not task.done()

    assert state.repo_refresher is None
    assert task.done()


def test_repo_map_lookup_is_pure_dict_read_for_raw_root_without_filesystem_calls(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    (repo / "nested").mkdir(parents=True)
    norm_repo = _norm(repo)
    raw_root = f"{norm_repo}/nested/.."

    monkeypatch.setattr(
        subprocess,
        "run",
        lambda argv, **kwargs: _completed(
            f"worktree {norm_repo}\nHEAD 111\nbranch refs/heads/main\n"
        ),
    )

    repo_map = RepoMap()
    repo_map.refresh([raw_root])

    def fail_fs(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("RepoMap.lookup must not touch the filesystem")

    with monkeypatch.context() as mp:
        mp.setattr(Path, "resolve", fail_fs)
        mp.setattr(Path, "exists", fail_fs)
        raw_result = repo_map.lookup(raw_root)
        norm_result = repo_map.lookup(norm_repo)
        missing_result = repo_map.lookup("/unmapped/root")

    assert raw_result == RepoInfo(repo_root=norm_repo, branch="main", removed=False)
    assert norm_result == RepoInfo(repo_root=norm_repo, branch="main", removed=False)
    assert missing_result is None


def test_repo_map_subdirectory_root_inherits_deepest_worktree_branch_and_removed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    main = tmp_path / "repo"
    main_sub = main / "packages" / "core"
    wt = main / ".claude" / "worktrees" / "feat"
    wt_sub = wt / "packages" / "ui"
    prunable_wt = tmp_path / "prunable-wt"
    prunable_sub = prunable_wt / "nested"
    main_sub.mkdir(parents=True)
    wt_sub.mkdir(parents=True)
    prunable_sub.mkdir(parents=True)

    porcelain = (
        f"worktree {_norm(main)}\nHEAD 111\nbranch refs/heads/main\n\n"
        f"worktree {_norm(wt)}\nHEAD 222\nbranch refs/heads/feat/ui\n\n"
        f"worktree {_norm(prunable_wt)}\nHEAD 333\nbranch refs/heads/old-branch\n"
        "prunable gitdir file points to non-existent location\n"
    )

    monkeypatch.setattr(subprocess, "run", lambda argv, **kwargs: _completed(porcelain))
    repo_map = RepoMap()
    repo_map.refresh([str(main_sub), str(wt_sub), str(prunable_sub)])

    assert repo_map.lookup(str(main_sub)) == RepoInfo(
        repo_root=_norm(main), branch="main", removed=False
    )
    assert repo_map.lookup(str(wt_sub)) == RepoInfo(
        repo_root=_norm(main), branch="feat/ui", removed=False
    )
    assert repo_map.lookup(str(prunable_sub)) == RepoInfo(
        repo_root=_norm(main), branch="old-branch", removed=True
    )


@pytest.mark.asyncio
async def test_repo_options_pruning_and_windows_paths_with_show_removed(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        p_win_main = db.upsert_project(project_id="p-win-main", root=r"C:\Repos\App")
        p_win_gone = db.upsert_project(project_id="p-win-gone", root=r"C:\Repos\App\.claude\worktrees\gone")
        p_all_gone = db.upsert_project(project_id="p-all-gone", root=r"C:\Repos\Dead")
        p_orphan = db.upsert_project(project_id="p-orphan", root="/missing/orphan")
        p_miss = db.upsert_project(project_id="p-miss", root="/cache/miss")

        for idx, pid in enumerate((p_win_main.id, p_win_gone.id, p_all_gone.id, p_orphan.id, p_miss.id)):
            db.create_job(
                job_id=f"j-{idx}",
                project_id=pid,
                agent="advise",
                profile="base",
                prompt="p",
                plan_json="{}",
                session="s",
            )

        class SpyRefresher:
            def __init__(self) -> None:
                self.signals = 0

            def signal(self) -> None:
                self.signals += 1

        refresher = SpyRefresher()
        state = DashboardState(runtime=SimpleNamespace(database=db))
        state.repo_refresher = refresher  # type: ignore[assignment]
        state.repos._entries = {
            r"C:\Repos\App": RepoInfo(repo_root="C:/Repos/App", branch="main", removed=False),
            r"C:\Repos\App\.claude\worktrees\gone": RepoInfo(
                repo_root="C:/Repos/App", branch="gone", removed=True
            ),
            r"C:\Repos\Dead": RepoInfo(repo_root="C:/Repos/Dead", branch="old", removed=True),
            "/missing/orphan": RepoInfo(repo_root=REMOVED_WORKTREES_GROUP, branch="", removed=True),
        }
        app = Starlette(routes=register_dashboard_routes(state))

        # Default (show_removed off): removes gone worktree, all-gone repo, and sentinel group; keeps cache miss.
        status, body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
        assert status == 200
        assert {j["id"] for j in body["jobs"]} == {"j-0", "j-4"}
        assert refresher.signals == 1
        assert body["options"]["repos"] == [
            {
                "root": "/cache/miss",
                "worktrees": [
                    {"project_id": p_miss.id, "root": "/cache/miss", "branch": "", "removed": False},
                ],
            },
            {
                "root": "C:/Repos/App",
                "worktrees": [
                    {"project_id": p_win_main.id, "root": r"C:\Repos\App", "branch": "main", "removed": False},
                ],
            },
        ]

        # show_removed=1 restores removed worktrees, all-removed repos, and the sentinel group.
        status, shown, _ = await api_request(app, "/dashboard/api/jobs?show_removed=1", method="GET")
        assert status == 200
        assert {j["id"] for j in shown["jobs"]} == {"j-0", "j-1", "j-2", "j-3", "j-4"}
        assert [group["root"] for group in shown["options"]["repos"]] == [
            "/cache/miss",
            "C:/Repos/App",
            "C:/Repos/Dead",
            REMOVED_WORKTREES_GROUP,
        ]
        assert len(shown["options"]["repos"][1]["worktrees"]) == 2
    finally:
        db.close()


@pytest.mark.asyncio
async def test_project_roots_includes_progress_only_roots_and_project_roots(tmp_path: Path) -> None:
    from refract.api.mcp import app as server_app
    from refract.scheduling.progress import ProgressBoard

    db = Database(tmp_path / "refract.db")
    try:
        project_root = _norm(tmp_path / "with-job")
        progress_only_root = _norm(tmp_path / "progress-only")
        db.upsert_project(project_id="p1", root=project_root)

        board = ProgressBoard()
        board.publish(progress_only_root, "Phase 1", [{"title": "Step 1", "status": "in_progress"}])

        runtime = SimpleNamespace(database=db, progress_board=board)
        roots = await server_app._project_roots(runtime)
        assert project_root in roots
        assert progress_only_root in roots
    finally:
        db.close()


@pytest.mark.asyncio
async def test_project_roots_does_not_prune_expired_progress_entry(tmp_path: Path) -> None:
    from refract.api.mcp import app as server_app
    from refract.scheduling import progress as progress_mod
    from refract.scheduling.progress import ProgressBoard

    db = Database(tmp_path / "refract.db")
    try:
        board = ProgressBoard()
        root = _norm(tmp_path / "expired")
        board.publish(root, "Phase 1", [{"title": "Step 1", "status": "done"}], now=1.0)
        target = board.expiry_target(root)
        assert target is not None
        version, finished_at = target

        runtime = SimpleNamespace(database=db, progress_board=board)
        roots = await server_app._project_roots(runtime)
        assert root in roots
        assert board.expiry_target(root) == target
        expired_at = finished_at + progress_mod.EXPIRY_SECONDS + 1.0
        assert board.expire_if_matching(root, version, expired_at) == (True, 0.0)
    finally:
        db.close()
