"""Repository and worktree mapping backed by periodic background git refreshes."""

from __future__ import annotations

import asyncio
import inspect
import os
import subprocess
import threading
from collections.abc import Awaitable, Callable, Iterable, Sequence
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import cast

from refract.logging_setup import get_logger

log = get_logger("dashboard")

REMOVED_WORKTREES_GROUP = "Removed worktrees"
GIT_TIMEOUT_S = 10
REFRESH_INTERVAL_S = 60.0


@dataclass(slots=True, frozen=True)
class WorktreeEntry:
    path: str
    branch: str = ""
    prunable: bool = False


@dataclass(slots=True, frozen=True)
class RepoInfo:
    repo_root: str
    branch: str
    removed: bool


def normalize_path(path: str) -> str:
    """Normalize a filesystem path to resolved POSIX form; preserve empty and sentinel values."""
    if not path or path == REMOVED_WORKTREES_GROUP:
        return path
    try:
        return Path(path).resolve().as_posix()
    except (OSError, RuntimeError):
        return Path(path).as_posix()


def repo_compare_key(path: str) -> str:
    """Pure-string, case-normalized comparison key without touching the filesystem."""
    if not path or path == REMOVED_WORKTREES_GROUP:
        return path
    posix = path.replace("\\", "/")
    if len(posix) == 3 and posix[1:3] == ":/":
        return os.path.normcase(posix)
    return os.path.normcase(PurePosixPath(posix).as_posix())


def _path_parts(norm_path: str) -> tuple[str, ...]:
    return Path(os.path.normcase(norm_path)).parts


def _path_exists(norm_path: str) -> bool:
    try:
        return Path(norm_path).exists()
    except OSError:
        return False


def parse_worktree_porcelain(output: str) -> list[WorktreeEntry]:
    """Parse `git worktree list --porcelain` stdout into structured entries."""
    entries: list[WorktreeEntry] = []
    current_path: str | None = None
    branch = ""
    prunable = False

    def flush() -> None:
        nonlocal current_path, branch, prunable
        if current_path is not None:
            entries.append(
                WorktreeEntry(path=current_path, branch=branch, prunable=prunable)
            )
        current_path = None
        branch = ""
        prunable = False

    for line in output.splitlines():
        if not line:
            flush()
            continue
        if line.startswith("worktree "):
            flush()
            current_path = line[len("worktree "):]
        elif current_path is None:
            continue
        elif line.startswith("branch "):
            branch = line[len("branch "):].removeprefix("refs/heads/")
        elif line == "prunable" or line.startswith("prunable "):
            prunable = True
    flush()
    return entries


def _run_git_worktree_list(root: str) -> list[WorktreeEntry] | None:
    try:
        completed = subprocess.run(
            ["git", "-C", root, "worktree", "list", "--porcelain"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=GIT_TIMEOUT_S,
            check=False,
            shell=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    entries = parse_worktree_porcelain(completed.stdout)
    return entries or None


def _deepest_containing[T](
    target_path: str,
    candidates: Iterable[tuple[tuple[str, ...], T]],
) -> T | None:
    target_parts = _path_parts(target_path)
    best_depth = -1
    best_value: T | None = None
    for parts, value in candidates:
        depth = len(parts)
        if depth < len(target_parts) and depth > best_depth and target_parts[:depth] == parts:
            best_depth = depth
            best_value = value
    return best_value


class RepoMap:
    """Thread-safe map from project root to repository metadata."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._entries: dict[str, RepoInfo] = {}

    def refresh(self, roots: Iterable[str]) -> None:
        """Refresh entries for `roots` by invoking git once per existing repository."""
        unique_roots: dict[str, str] = {}
        raw_by_key: dict[str, list[str]] = {}
        for raw in roots:
            if not raw or raw.startswith("ssh://"):
                continue
            norm = normalize_path(raw)
            key = os.path.normcase(norm)
            unique_roots.setdefault(key, norm)
            raw_by_key.setdefault(key, []).append(raw)

        existing: list[tuple[str, str]] = []
        missing: list[tuple[str, str]] = []
        for key, norm in unique_roots.items():
            if _path_exists(norm):
                existing.append((key, norm))
            else:
                missing.append((key, norm))

        norm_entries: dict[str, RepoInfo] = {}
        extra_aliases: list[tuple[str, RepoInfo]] = []
        known_existing: dict[str, tuple[tuple[str, ...], str]] = {}

        for key, norm in existing:
            if key in norm_entries:
                continue
            worktrees = _run_git_worktree_list(norm)
            if worktrees is None:
                norm_entries[key] = RepoInfo(repo_root=norm, branch="", removed=False)
                known_existing[key] = (_path_parts(norm), norm)
                continue
            repo_root = normalize_path(worktrees[0].path)
            listed_worktrees: list[tuple[tuple[str, ...], RepoInfo]] = []
            for wt in worktrees:
                wt_norm = normalize_path(wt.path)
                wt_key = os.path.normcase(wt_norm)
                wt_removed = wt.prunable or not _path_exists(wt_norm)
                wt_info = RepoInfo(
                    repo_root=repo_root,
                    branch=wt.branch,
                    removed=wt_removed,
                )
                wt_parts = _path_parts(wt_norm)
                norm_entries[wt_key] = wt_info
                extra_aliases.append((wt_norm, wt_info))
                extra_aliases.append((wt.path, wt_info))
                listed_worktrees.append((wt_parts, wt_info))
                if not wt_removed:
                    known_existing[wt_key] = (wt_parts, repo_root)
            if key not in norm_entries:
                contained = _deepest_containing(norm, listed_worktrees)
                norm_entries[key] = (
                    contained
                    if contained is not None
                    else RepoInfo(repo_root=repo_root, branch="", removed=False)
                )
            if key not in known_existing and not norm_entries[key].removed:
                known_existing[key] = (_path_parts(norm), norm_entries[key].repo_root)

        for key, norm in missing:
            if key in norm_entries:
                continue
            repo_root = _deepest_containing(norm, known_existing.values()) or REMOVED_WORKTREES_GROUP
            norm_entries[key] = RepoInfo(repo_root=repo_root, branch="", removed=True)

        final_entries: dict[str, RepoInfo] = dict(norm_entries)
        for alias, info in extra_aliases:
            final_entries[alias] = info
            final_entries[os.path.normcase(alias)] = info
        for key, norm in unique_roots.items():
            info = norm_entries[key]
            final_entries[norm] = info
            for raw in raw_by_key[key]:
                final_entries[raw] = info
                final_entries[os.path.normcase(raw)] = info

        with self._lock:
            self._entries = final_entries

    def lookup(self, root: str) -> RepoInfo | None:
        """Return repository info for `root` from the cached map without touching the filesystem."""
        if not root:
            return None
        with self._lock:
            entries = self._entries
        info = entries.get(root)
        if info is not None:
            return info
        return entries.get(os.path.normcase(root))


class RepoRefresher:
    """Periodically refreshes a `RepoMap` in a background thread and wakes on demand."""

    def __init__(
        self,
        repo_map: RepoMap,
        get_roots: Callable[[], Sequence[str] | Awaitable[Sequence[str]]],
        *,
        interval_s: float = REFRESH_INTERVAL_S,
    ) -> None:
        self.repo_map = repo_map
        self._get_roots = get_roots
        self._interval_s = interval_s
        self._loop: asyncio.AbstractEventLoop | None = None
        self._wake: asyncio.Event | None = None
        self._task: asyncio.Task[None] | None = None

    @property
    def task(self) -> asyncio.Task[None] | None:
        return self._task

    def start(self) -> None:
        if self._task is not None and not self._task.done():
            return
        self._loop = asyncio.get_running_loop()
        self._wake = asyncio.Event()
        self._task = asyncio.create_task(self._run(), name="refract-repo-refresh")

    def signal(self) -> None:
        """Wake the refresher to run immediately; safe to call from any thread."""
        loop = self._loop
        wake = self._wake
        if loop is None or wake is None or loop.is_closed():
            return
        try:
            running = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if running is loop:
            wake.set()
        else:
            try:
                loop.call_soon_threadsafe(wake.set)
            except RuntimeError:
                pass

    async def stop(self) -> None:
        task = self._task
        self._task = None
        self._wake = None
        self._loop = None
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    async def _load_roots(self) -> Sequence[str]:
        if inspect.iscoroutinefunction(self._get_roots):
            return cast(Sequence[str], await self._get_roots())
        result = await asyncio.to_thread(self._get_roots)
        if inspect.isawaitable(result):
            return cast(Sequence[str], await result)
        return result

    async def _run(self) -> None:
        while True:
            wake = self._wake
            if wake is None:
                return
            wake.clear()
            try:
                roots = await self._load_roots()
                await asyncio.to_thread(self.repo_map.refresh, roots)
            except asyncio.CancelledError:
                raise
            except Exception:
                log.warning(
                    "Repository map refresh failed",
                    exc_info=True,
                    extra={"event": "dashboard.repo_refresh_failed"},
                )
            try:
                await asyncio.wait_for(wake.wait(), timeout=self._interval_s)
            except TimeoutError:
                pass
