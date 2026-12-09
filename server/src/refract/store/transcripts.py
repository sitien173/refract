"""Transcript and result files. A transcript line counts only once `jobs.events_committed` covers it."""

from __future__ import annotations

import json
import os
import sqlite3
import threading
from collections import deque
from collections.abc import Sequence
from pathlib import Path
from typing import Any, BinaryIO

from refract.models import TERMINAL_STATES
from refract.store.pool import tx

_MAX_CURSORS_PER_JOB = 8
_LOCK_STRIPES = 16
_TAIL_CHUNK = 8192
_MAX_TAIL_SKIP = 64


class Transcripts:
    """Append JSON lines to `streams/<job_id>.jsonl`, then commit the count; readers stop at the count."""

    def __init__(self, streams_dir: Path, results_dir: Path) -> None:
        self.streams_dir = streams_dir
        self.results_dir = results_dir
        self._offsets: tuple[dict[str, tuple[int, int]], ...] = tuple({} for _ in range(_LOCK_STRIPES))
        # job_id -> {seq: byte offset just after line seq}; a reader at cursor `seq` seeks instead of scanning.
        # Guarded by its own lock so reads never wait on an append; `_epoch` counts drops.
        self._cursors: dict[str, dict[int, int]] = {}
        self._cursor_lock = threading.Lock()
        self._epoch = 0
        self._locks: tuple[threading.Lock, ...] = tuple(threading.Lock() for _ in range(_LOCK_STRIPES))

    @staticmethod
    def _stripe(job_id: str) -> int:
        return hash(job_id) % _LOCK_STRIPES

    def _lock_for(self, job_id: str) -> threading.Lock:
        return self._locks[self._stripe(job_id)]

    def stream_path(self, job_id: str) -> Path:
        return self.streams_dir / f"{job_id}.jsonl"

    def result_path(self, job_id: str) -> Path:
        return self.results_dir / f"{job_id}.md"

    def append(self, conn: sqlite3.Connection, job_id: str, events: Sequence[dict[str, Any]]) -> None:
        """Write the events as lines after the committed ones, then raise `events_committed` in a transaction.

        Lines left by a crash between the write and the commit are overwritten.
        """
        if not events:
            return
        payload = "".join(json.dumps(event, ensure_ascii=False) + "\n" for event in events).encode("utf-8")
        self.streams_dir.mkdir(mode=0o700, exist_ok=True)
        path = self.stream_path(job_id)
        stripe = self._stripe(job_id)
        with self._locks[stripe]:
            offsets = self._offsets[stripe]
            row = conn.execute("SELECT events_committed FROM jobs WHERE id=?", (job_id,)).fetchone()
            committed = row["events_committed"] if row else 0
            cached = offsets.get(job_id)
            offset = cached[1] if cached and cached[0] == committed else self._committed_offset(path, committed)
            descriptor = os.open(path, os.O_RDWR | os.O_CREAT, 0o600)
            with os.fdopen(descriptor, "r+b") as handle:
                handle.seek(offset)
                handle.truncate()
                handle.write(payload)
            with tx(conn):
                conn.execute("UPDATE jobs SET events_committed=events_committed+? WHERE id=?", (len(events), job_id))
            offsets[job_id] = (committed + len(events), offset + len(payload))

    @staticmethod
    def _committed_offset(path: Path, committed: int) -> int:
        offset = 0
        try:
            with path.open("rb") as handle:
                for _ in range(committed):
                    if not handle.readline():
                        break
                offset = handle.tell()
        except FileNotFoundError:
            pass
        return offset

    def read(self, conn: sqlite3.Connection, job_id: str, after: int, limit: int) -> tuple[list[dict[str, Any]], int, bool]:
        """Return up to `limit` events after line `after`, the last seq returned, and whether more are committed."""
        # Taken before the state read: a drop after this point makes `_remember` skip, so a job that turns
        # terminal during the read leaves no cursors behind.
        epoch = self._epoch
        row = conn.execute("SELECT events_committed, state FROM jobs WHERE id=?", (job_id,)).fetchone()
        committed = row["events_committed"] if row else 0
        # A finished job's transcript is no longer paged live, so its cursors are not kept.
        cache = row is not None and row["state"] not in TERMINAL_STATES
        events: list[dict[str, Any]] = []
        last = after
        try:
            handle = self.stream_path(job_id).open("rb")
        except FileNotFoundError:
            return events, last, False
        with handle:
            offset = None if after >= committed else self._seek(handle, job_id, after, cache, epoch)
            if offset is None:
                return events, last, False
            for seq in range(after + 1, committed + 1):
                line = handle.readline()
                if not line:
                    break
                if len(events) >= limit:
                    if cache and last > after:
                        self._remember(job_id, last, offset, epoch)
                    return events, last, True
                offset += len(line)
                events.append(self._parse_line(line, seq))
                last = seq
            if cache and last > after:
                self._remember(job_id, last, offset, epoch)
        return events, last, False

    def tail(
        self,
        conn: sqlite3.Connection,
        job_id: str,
        limit: int = 3,
        *,
        committed: int | None = None,
    ) -> list[dict[str, Any]]:
        """Return up to the last `limit` committed events for `job_id`, oldest first."""
        if limit <= 0:
            return []
        if committed is None:
            row = conn.execute("SELECT events_committed FROM jobs WHERE id=?", (job_id,)).fetchone()
            committed = int(row["events_committed"]) if row else 0
        if committed <= 0:
            return []
        cached = self._offsets[self._stripe(job_id)].get(job_id)
        end_offset: int | None = None
        try:
            with self.stream_path(job_id).open("rb") as handle:
                raw = (
                    self._tail_from_offset(handle, cached[1], cached[0], committed, limit)
                    if cached is not None
                    else None
                )
                if raw is None:
                    raw, end_offset = self._tail_scan(handle, committed, limit)
        except OSError:
            return []
        if end_offset is not None:
            self._remember_offset(job_id, committed, end_offset)
        return [self._parse_line(line, seq) for seq, line in raw]

    def _remember_offset(self, job_id: str, committed: int, end_offset: int) -> None:
        stripe = self._stripe(job_id)
        with self._lock_for(job_id):
            offsets = self._offsets[stripe]
            existing = offsets.get(job_id)
            if existing is None or existing[0] < committed:
                offsets[job_id] = (committed, end_offset)

    @staticmethod
    def _parse_line(line: bytes, seq: int) -> dict[str, Any]:
        try:
            payload = json.loads(line.decode("utf-8", errors="replace"))
        except ValueError:
            payload = None
        return {**(payload if isinstance(payload, dict) else {"kind": "invalid", "data": {}}), "seq": seq}

    @staticmethod
    def _tail_from_offset(
        handle: BinaryIO, end_offset: int, cached_count: int, committed: int, limit: int
    ) -> list[tuple[int, bytes]] | None:
        if end_offset <= 0:
            return None
        skip = cached_count - committed
        if skip < 0 or skip > _MAX_TAIL_SKIP:
            return None
        handle.seek(0, os.SEEK_END)
        if end_offset > handle.tell():
            return None
        handle.seek(end_offset - 1)
        if handle.read(1) != b"\n":
            return None
        need = min(limit, committed) + skip
        pos = end_offset
        newlines = 0
        chunks: list[bytes] = []
        while pos > 0 and newlines <= need:
            step = min(_TAIL_CHUNK, pos)
            pos -= step
            handle.seek(pos)
            chunk = handle.read(step)
            if len(chunk) != step:
                return None
            chunks.append(chunk)
            newlines += chunk.count(b"\n")
        buf = b"".join(reversed(chunks))
        if not buf.endswith(b"\n"):
            return None
        lines = buf[:-1].split(b"\n")
        if pos == 0:
            if len(lines) != cached_count:
                return None
        elif len(lines) <= need:
            return None
        window = lines[-need:]
        selected = window[:-skip] if skip else window
        first_seq = committed - len(selected) + 1
        return [(first_seq + index, line) for index, line in enumerate(selected)]

    @staticmethod
    def _tail_scan(handle: BinaryIO, committed: int, limit: int) -> tuple[list[tuple[int, bytes]], int | None]:
        handle.seek(0)
        ring: deque[tuple[int, bytes]] = deque(maxlen=limit)
        read_lines = 0
        offset = 0
        last_line = b""
        for seq in range(1, committed + 1):
            line = handle.readline()
            if not line:
                break
            read_lines = seq
            offset += len(line)
            last_line = line
            ring.append((seq, line))
        end_offset = offset if read_lines == committed and last_line.endswith(b"\n") else None
        return list(ring), end_offset

    def _seek(self, handle: BinaryIO, job_id: str, after: int, cache: bool, epoch: int) -> int | None:
        """Position `handle` at the start of line `after + 1` and return its offset; None when the file has fewer lines."""
        if after == 0:
            return 0
        with self._cursor_lock:
            offset = self._cursors.get(job_id, {}).get(after)
        if offset is not None:
            # A line start follows a newline; anything else means the file was replaced under the cache.
            handle.seek(offset - 1)
            if handle.read(1) == b"\n":
                return offset
            with self._cursor_lock:
                self._cursors.pop(job_id, None)
            handle.seek(0)
        offset = 0
        for _ in range(after):
            line = handle.readline()
            if not line:
                return None
            offset += len(line)
        if cache:
            self._remember(job_id, after, offset, epoch)
        return offset

    def _remember(self, job_id: str, seq: int, offset: int, epoch: int) -> None:
        with self._cursor_lock:
            if epoch != self._epoch:
                return
            cursors = self._cursors.setdefault(job_id, {})
            cursors.pop(seq, None)
            cursors[seq] = offset
            while len(cursors) > _MAX_CURSORS_PER_JOB:
                del cursors[next(iter(cursors))]

    def _drop_cursors(self, job_id: str) -> None:
        with self._cursor_lock:
            self._epoch += 1
            self._cursors.pop(job_id, None)

    def write_result(self, job_id: str, text: str) -> None:
        """Write the result, which happens once when the job turns terminal; drop its read cursors."""
        self._drop_cursors(job_id)
        self.results_dir.mkdir(mode=0o700, exist_ok=True)
        descriptor = os.open(self.result_path(job_id), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            handle.write(text)

    def remove(self, job_id: str) -> None:
        self.stream_path(job_id).unlink(missing_ok=True)
        self.result_path(job_id).unlink(missing_ok=True)
        stripe = self._stripe(job_id)
        with self._locks[stripe]:
            self._offsets[stripe].pop(job_id, None)
        self._drop_cursors(job_id)
