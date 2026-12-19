import asyncio
import threading

import pytest

from refract.api.http import repos
from refract.api.http.overview import _repo_info
from refract.remote.paths import format_remote_path, parse_remote_path


def test_remote_and_local_paths():
    assert parse_remote_path("C:/x") is None
    assert parse_remote_path("C:\\x") is None
    windows = parse_remote_path("ssh://host/C:/project")
    assert windows is not None and windows.path == "C:/project"
    assert format_remote_path("host", "C:/project") == "ssh://host/C:/project"
    remote = parse_remote_path("ssh://host/tmp/x")
    assert remote is not None
    assert remote.path == "/tmp/x"
    assert format_remote_path("host", "/tmp/x") == "ssh://host/tmp/x"


@pytest.mark.asyncio
async def test_background_refresh_skips_remote_roots_before_local_operations(tmp_path, monkeypatch):
    remote = "ssh://host/tmp/project"
    local = str(tmp_path)
    normalized = []
    git_roots = []
    finished = threading.Event()
    original_normalize = repos.normalize_path

    def normalize(path):
        normalized.append(path)
        return original_normalize(path)

    def git(root):
        git_roots.append(root)

    repo_map = repos.RepoMap()
    original_refresh = repo_map.refresh

    def refresh(roots):
        original_refresh(roots)
        finished.set()

    monkeypatch.setattr(repos, "normalize_path", normalize)
    monkeypatch.setattr(repos, "_run_git_worktree_list", git)
    monkeypatch.setattr(repo_map, "refresh", refresh)
    refresher = repos.RepoRefresher(repo_map, lambda: [remote, local])
    refresher.start()
    try:
        assert await asyncio.to_thread(finished.wait, 5)
    finally:
        await refresher.stop()

    assert normalized == [local]
    assert git_roots == [original_normalize(local)]
    assert repo_map.lookup(remote) is None
    assert repo_map.lookup(local) is not None


def test_overview_does_not_lookup_or_signal_remote_roots():
    class Repos:
        def lookup(self, root):
            pytest.fail(f"unexpected lookup: {root}")

    assert _repo_info(Repos(), "ssh://host/tmp/project") == (None, False)
