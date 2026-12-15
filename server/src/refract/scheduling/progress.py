"""In-memory Coordinator progress snapshots per repository."""

from __future__ import annotations

import threading
import time
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from typing import Any

from refract.api.http.repos import repo_compare_key

EXPIRY_SECONDS = 600.0
IDLE_EXPIRY_SECONDS = 3600.0
_FINISHED_STATUSES = frozenset({"done", "skipped"})
_EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


def _format_utc(ts: float) -> str:
    return (_EPOCH + timedelta(seconds=ts)).isoformat()


def _copy_steps(steps: list[dict[str, str]]) -> list[dict[str, str]]:
    return [{"title": str(step["title"]), "status": str(step["status"])} for step in steps]


@dataclass(slots=True)
class _ProgressEntry:
    repo_root: str
    title: str
    steps: list[dict[str, str]]
    first_seen_at: float
    updated_at: float
    finished_at: float | None
    version: int


def _deadline(entry: _ProgressEntry) -> float:
    """Return when `entry` expires: after completion, or after a long time with no update."""
    if entry.finished_at is not None:
        return entry.finished_at + EXPIRY_SECONDS
    return entry.updated_at + IDLE_EXPIRY_SECONDS


class ProgressBoard:
    """In-memory latest Coordinator progress per repository with completion and idle expiry."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._entries: dict[str, _ProgressEntry] = {}
        self._version = 0

    def _prune_locked(self, now: float) -> None:
        expired = [key for key, entry in self._entries.items() if now >= _deadline(entry)]
        for key in expired:
            del self._entries[key]

    def publish(
        self,
        root: str,
        title: str,
        steps: list[dict[str, str]],
        now: float | None = None,
    ) -> None:
        """Record the latest progress snapshot for `root`, restarting `first_seen_at` on a new run."""
        ts = time.time() if now is None else now
        key = repo_compare_key(root)
        copied_steps = _copy_steps(steps)
        finished = bool(copied_steps) and all(
            step["status"] in _FINISHED_STATUSES for step in copied_steps
        )
        with self._lock:
            self._prune_locked(ts)
            existing = self._entries.get(key)
            identical_resend = (
                finished
                and existing is not None
                and existing.finished_at is not None
                and existing.title == title
                and existing.steps == copied_steps
            )
            if existing is not None and identical_resend:
                first_seen = existing.first_seen_at
                finished_at = existing.finished_at
            elif existing is None or existing.finished_at is not None:
                first_seen = ts
                finished_at = ts if finished else None
            else:
                first_seen = existing.first_seen_at
                finished_at = ts if finished else None
            self._version += 1
            self._entries[key] = _ProgressEntry(
                repo_root=root,
                title=title,
                steps=copied_steps,
                first_seen_at=first_seen,
                updated_at=ts,
                finished_at=finished_at,
                version=self._version,
            )

    def snapshots(self, now: float | None = None) -> list[dict[str, Any]]:
        """Return active and unexpired finished snapshots ordered newest `updated_at` first."""
        ts = time.time() if now is None else now
        with self._lock:
            self._prune_locked(ts)
            ordered = sorted(
                self._entries.values(),
                key=lambda entry: (-entry.updated_at, -entry.version, entry.repo_root),
            )
            return [
                {
                    "repo_root": entry.repo_root,
                    "title": entry.title,
                    "steps": _copy_steps(entry.steps),
                    "first_seen_at": _format_utc(entry.first_seen_at),
                    "updated_at": _format_utc(entry.updated_at),
                    "finished_at": (
                        None if entry.finished_at is None else _format_utc(entry.finished_at)
                    ),
                }
                for entry in ordered
            ]

    def roots(self) -> list[str]:
        """Return the `repo_root` of each stored entry without pruning or changing any entry."""
        with self._lock:
            return [entry.repo_root for entry in self._entries.values()]

    def expiry_target(self, root: str) -> tuple[int, float] | None:
        """Return `(version, deadline)` when `root` has a snapshot, else None."""
        key = repo_compare_key(root)
        with self._lock:
            entry = self._entries.get(key)
            if entry is None:
                return None
            return entry.version, _deadline(entry)

    def expire_if_matching(
        self, root: str, expected_version: int, now: float | None = None
    ) -> tuple[bool, float]:
        """Remove `root` only if its version matches and expiry has elapsed."""
        ts = time.time() if now is None else now
        key = repo_compare_key(root)
        with self._lock:
            entry = self._entries.get(key)
            if entry is None or entry.version != expected_version:
                return False, 0.0
            remaining = _deadline(entry) - ts
            if remaining > 0.001:
                return False, remaining
            del self._entries[key]
            return True, 0.0

    def remove_if_matching(self, root: str, updated_at: str) -> bool:
        """Remove `root` only if its snapshot still has the `updated_at` that the caller saw."""
        key = repo_compare_key(root)
        with self._lock:
            entry = self._entries.get(key)
            if entry is None or _format_utc(entry.updated_at) != updated_at:
                return False
            del self._entries[key]
            return True


__all__ = ["EXPIRY_SECONDS", "IDLE_EXPIRY_SECONDS", "ProgressBoard"]
