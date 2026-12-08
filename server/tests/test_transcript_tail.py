"""Tail reads for job transcript files."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Self

import pytest

from refract.store.database import Database


def _create_job(db: Database, job_id: str = "job-1") -> str:
    project = db.upsert_project(project_id="proj-1", root="/proj")
    db.create_job(
        job_id=job_id,
        project_id=project.id,
        agent="consult",
        profile="balanced",
        prompt="hello",
        plan_json="{}",
        session="sess-1",
    )
    db.start_job(job_id)
    return job_id


def _commit(db: Database, job_id: str, count: int) -> None:
    with db._connection:
        db._connection.execute("UPDATE jobs SET events_committed=? WHERE id=?", (count, job_id))


def test_tail_stream_returns_all_events_when_fewer_than_limit(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        assert db.tail_stream(job_id, 3) == []

        db.append_stream(job_id, [{"kind": "text", "ts": 100, "data": "first"}])
        assert db.tail_stream(job_id, 3) == [{"seq": 1, "kind": "text", "ts": 100, "data": "first"}]

        db.append_stream(job_id, [{"kind": "tool", "ts": 200, "data": {"name": "ls"}}])
        assert db.tail_stream(job_id, 3) == [
            {"seq": 1, "kind": "text", "ts": 100, "data": "first"},
            {"seq": 2, "kind": "tool", "ts": 200, "data": {"name": "ls"}},
        ]
        assert db.tail_stream(job_id, 0) == []
    finally:
        db.close()


def test_tail_stream_returns_last_three_events_oldest_first_when_more_than_limit(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(
            job_id,
            [{"kind": "text", "ts": i * 10, "data": f"line-{i}"} for i in range(1, 11)],
        )
        expected = [
            {"seq": 8, "kind": "text", "ts": 80, "data": "line-8"},
            {"seq": 9, "kind": "text", "ts": 90, "data": "line-9"},
            {"seq": 10, "kind": "text", "ts": 100, "data": "line-10"},
        ]
        assert db.tail_stream(job_id, 3) == expected
    finally:
        db.close()

    reopened = Database(tmp_path / "refract.db")
    try:
        assert reopened.tail_stream(job_id, 3) == expected
    finally:
        reopened.close()


def test_tail_stream_ignores_partial_and_complete_uncommitted_trailing_lines(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(
            job_id,
            [{"kind": "text", "data": f"evt-{i}"} for i in range(1, 5)],
        )
        with db.stream_path(job_id).open("ab") as handle:
            handle.write(b'{"kind": "text", "data": "partial-uncommitted')

        expected = [
            {"seq": 2, "kind": "text", "data": "evt-2"},
            {"seq": 3, "kind": "text", "data": "evt-3"},
            {"seq": 4, "kind": "text", "data": "evt-4"},
        ]
        assert db.tail_stream(job_id, 3) == expected

        with db.stream_path(job_id).open("ab") as handle:
            handle.write(b'"}\n{"kind": "text", "data": "uncommitted-complete"}\n')
        assert db.tail_stream(job_id, 3) == expected
    finally:
        db.close()

    reopened = Database(tmp_path / "refract.db")
    try:
        assert reopened.tail_stream(job_id, 3) == expected
    finally:
        reopened.close()


def test_tail_stream_with_two_committed_and_partial_uncommitted_line(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.streams_dir.mkdir(parents=True, exist_ok=True)
        raw = (
            b'{"kind": "a", "data": "1"}\n'
            b'{"kind": "b", "data": "2"}\n'
            b'{"kind": "c", "data": "incomplete'
        )
        db.stream_path(job_id).write_bytes(raw)
        _commit(db, job_id, 2)

        assert db.tail_stream(job_id, 3) == [
            {"seq": 1, "kind": "a", "data": "1"},
            {"seq": 2, "kind": "b", "data": "2"},
        ]
    finally:
        db.close()


def test_tail_stream_handles_crlf_line_endings(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.streams_dir.mkdir(parents=True, exist_ok=True)
        lines = [
            json.dumps({"kind": "text", "ts": i, "data": f"win-{i}"}).encode("utf-8") + b"\r\n"
            for i in range(1, 6)
        ]
        payload = b"".join(lines)
        db.stream_path(job_id).write_bytes(payload + b'{"kind": "partial"')
        _commit(db, job_id, 5)

        expected = [
            {"seq": 3, "kind": "text", "ts": 3, "data": "win-3"},
            {"seq": 4, "kind": "text", "ts": 4, "data": "win-4"},
            {"seq": 5, "kind": "text", "ts": 5, "data": "win-5"},
        ]
        # Cold cache scan path with CRLF.
        assert db.tail_stream(job_id, 3) == expected

        # Warm offset path with CRLF and uncommitted trailing bytes.
        stripe = db._transcripts._stripe(job_id)
        db._transcripts._offsets[stripe][job_id] = (5, len(payload))
        assert db.tail_stream(job_id, 3) == expected
    finally:
        db.close()


def test_tail_stream_returns_empty_for_missing_or_unreadable_file(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        _commit(db, job_id, 3)
        assert db.tail_stream(job_id, 3) == []

        # A directory at the transcript path fails to open on Linux, macOS, and Windows.
        db.stream_path(job_id).mkdir(parents=True)
        assert db.tail_stream(job_id, 3) == []
        assert db.tail_stream("unknown-job", 3) == []
    finally:
        db.close()


class _CountingHandle:
    def __init__(self, handle: Any, on_bytes: Any) -> None:
        self._handle = handle
        self._on_bytes = on_bytes

    def __enter__(self) -> Self:
        self._handle.__enter__()
        return self

    def __exit__(self, *exc: object) -> Any:
        return self._handle.__exit__(*exc)

    def read(self, size: int = -1) -> bytes:
        data = self._handle.read(size)
        self._on_bytes(len(data))
        return data

    def readline(self, *args: Any) -> bytes:
        data = self._handle.readline(*args)
        self._on_bytes(len(data))
        return data

    def __getattr__(self, name: str) -> Any:
        return getattr(self._handle, name)


def test_tail_stream_known_offset_bounds_reads_and_json_parses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(
            job_id,
            [{"kind": "text", "data": f"line-{i}-" + ("x" * 120)} for i in range(1, 1001)],
        )
        file_size = db.stream_path(job_id).stat().st_size
        assert file_size > 100_000

        bytes_read = 0
        loads_calls = 0
        real_open = Path.open
        real_loads = json.loads
        stream = db.stream_path(job_id)

        def add_bytes(count: int) -> None:
            nonlocal bytes_read
            bytes_read += count

        def counting_open(self: Path, *args: Any, **kwargs: Any) -> Any:
            handle = real_open(self, *args, **kwargs)
            return _CountingHandle(handle, add_bytes) if self == stream else handle

        def counting_loads(*args: Any, **kwargs: Any) -> Any:
            nonlocal loads_calls
            loads_calls += 1
            return real_loads(*args, **kwargs)

        monkeypatch.setattr(Path, "open", counting_open)
        monkeypatch.setattr("refract.store.transcripts.json.loads", counting_loads)

        events = db.tail_stream(job_id, 3)

        assert [e["seq"] for e in events] == [998, 999, 1000]
        assert bytes_read < 20_000
        assert loads_calls == 3
    finally:
        db.close()

    reopened = Database(tmp_path / "refract.db")
    try:
        cold_loads = 0

        def counting_cold_loads(*args: Any, **kwargs: Any) -> Any:
            nonlocal cold_loads
            cold_loads += 1
            return real_loads(*args, **kwargs)

        monkeypatch.setattr("refract.store.transcripts.json.loads", counting_cold_loads)
        events = reopened.tail_stream(job_id, 3)
        assert [e["seq"] for e in events] == [998, 999, 1000]
        assert cold_loads == 3
    finally:
        reopened.close()


def test_tail_stream_handles_lines_larger_than_chunk_size(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        big = "z" * 12_000
        db.append_stream(
            job_id,
            [{"kind": "text", "data": f"{i}:{big}"} for i in range(1, 6)],
        )
        events = db.tail_stream(job_id, 3)
        assert [e["seq"] for e in events] == [3, 4, 5]
        assert [e["data"][:2] for e in events] == ["3:", "4:", "5:"]
        assert all(len(e["data"]) == len(big) + 2 for e in events)
    finally:
        db.close()


def test_tail_stream_preserves_read_cursors_and_does_not_take_append_lock(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(job_id, [{"kind": "text", "data": str(i)} for i in range(1, 11)])
        db.read_stream(job_id, 0, 5)
        cursors_before = dict(db._transcripts._cursors[job_id])

        with db._transcripts._lock_for(job_id):
            events = db.tail_stream(job_id, 3)

        assert [e["seq"] for e in events] == [8, 9, 10]
        assert db._transcripts._cursors[job_id] == cursors_before
    finally:
        db.close()


def test_tail_stream_respects_committed_snapshot_after_newer_append(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(job_id, [{"kind": "text", "data": f"v{i}"} for i in range(1, 6)])
        db.append_stream(job_id, [{"kind": "text", "data": f"v{i}"} for i in range(6, 8)])

        events = db.tail_stream(job_id, 3, committed=5)
        assert [(e["seq"], e["data"]) for e in events] == [(3, "v3"), (4, "v4"), (5, "v5")]
    finally:
        db.close()


def test_tail_stream_maps_invalid_json_and_utf8_and_rescans_replaced_file(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(job_id, [{"kind": "text", "data": "short"} for _ in range(3)])
        path = db.stream_path(job_id)
        path.write_bytes(
            b'{"kind": "ok", "seq": 999, "data": "a"}\n'
            b"[1, 2, 3]\n"
            b"\xff not json\n"
        )

        events = db.tail_stream(job_id, 3)
        assert events == [
            {"seq": 1, "kind": "ok", "data": "a"},
            {"seq": 2, "kind": "invalid", "data": {}},
            {"seq": 3, "kind": "invalid", "data": {}},
        ]
    finally:
        db.close()


def test_tail_stream_warms_offset_cache_on_cold_scan_for_bounded_second_call(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(
            job_id,
            [{"kind": "text", "data": f"line-{i}-" + ("x" * 120)} for i in range(1, 1001)],
        )
        stream = db.stream_path(job_id)
        file_size = stream.stat().st_size
        assert file_size > 100_000
    finally:
        db.close()

    reopened = Database(tmp_path / "refract.db")
    try:
        stripe = reopened._transcripts._stripe(job_id)
        assert job_id not in reopened._transcripts._offsets[stripe]

        bytes_read = 0
        scan_calls = 0
        lock_acquisitions = 0
        real_open = Path.open
        real_scan = reopened._transcripts._tail_scan
        real_lock = reopened._transcripts._lock_for(job_id)

        class _SpyLock:
            def __enter__(self) -> None:
                nonlocal lock_acquisitions
                real_lock.acquire()
                lock_acquisitions += 1

            def __exit__(self, *exc: object) -> None:
                real_lock.release()

        def add_bytes(count: int) -> None:
            nonlocal bytes_read
            bytes_read += count

        def counting_open(self: Path, *args: Any, **kwargs: Any) -> Any:
            handle = real_open(self, *args, **kwargs)
            return _CountingHandle(handle, add_bytes) if self == stream else handle

        def counting_scan(*args: Any, **kwargs: Any) -> Any:
            nonlocal scan_calls
            scan_calls += 1
            return real_scan(*args, **kwargs)

        monkeypatch.setattr(Path, "open", counting_open)
        monkeypatch.setattr(reopened._transcripts, "_tail_scan", counting_scan)
        monkeypatch.setattr(reopened._transcripts, "_lock_for", lambda _job_id: _SpyLock())

        first = reopened.tail_stream(job_id, 3)
        assert [e["seq"] for e in first] == [998, 999, 1000]
        assert scan_calls == 1
        assert lock_acquisitions == 1
        assert reopened._transcripts._offsets[stripe].get(job_id) == (1000, file_size)

        bytes_read = 0
        second = reopened.tail_stream(job_id, 3)
        assert [e["seq"] for e in second] == [998, 999, 1000]
        assert scan_calls == 1
        assert lock_acquisitions == 1
        assert bytes_read < 20_000
    finally:
        reopened.close()


def test_tail_stream_cached_offset_stays_correct_for_later_append_tail_and_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(job_id, [{"kind": "text", "data": f"evt-{i}"} for i in range(1, 6)])
        stream = db.stream_path(job_id)
        committed_size = stream.stat().st_size
        with stream.open("ab") as handle:
            handle.write(b'{"kind": "text", "data": "crash-tail')
    finally:
        db.close()

    reopened = Database(tmp_path / "refract.db")
    try:
        stripe = reopened._transcripts._stripe(job_id)
        assert job_id not in reopened._transcripts._offsets[stripe]

        initial_tail = reopened.tail_stream(job_id, 3)
        assert [(e["seq"], e["data"]) for e in initial_tail] == [(3, "evt-3"), (4, "evt-4"), (5, "evt-5")]
        assert reopened._transcripts._offsets[stripe].get(job_id) == (5, committed_size)

        def fail_committed_offset(*_args: Any, **_kwargs: Any) -> int:
            raise AssertionError("append should use the offset cached by tail")

        monkeypatch.setattr(reopened._transcripts, "_committed_offset", fail_committed_offset)

        reopened.append_stream(
            job_id,
            [{"kind": "text", "data": "evt-6"}, {"kind": "text", "data": "evt-7"}],
        )

        after_tail = reopened.tail_stream(job_id, 3)
        assert [(e["seq"], e["data"]) for e in after_tail] == [(5, "evt-5"), (6, "evt-6"), (7, "evt-7")]

        all_events, last, more, exists = reopened.read_stream(job_id, 0, 20)
        assert (last, more, exists) == (7, False, True)
        assert [(e["seq"], e["data"]) for e in all_events] == [(i, f"evt-{i}") for i in range(1, 8)]
        assert len(stream.read_bytes().splitlines()) == 7
    finally:
        reopened.close()


def test_tail_stream_does_not_cache_incomplete_or_unterminated_scan(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        short_job = _create_job(db, "job-short")
        db.streams_dir.mkdir(parents=True, exist_ok=True)
        db.stream_path(short_job).write_bytes(
            b'{"kind": "text", "data": "1"}\n'
            b'{"kind": "text", "data": "2"}\n'
        )
        _commit(db, short_job, 5)

        short_events = db.tail_stream(short_job, 3)
        assert [(e["seq"], e["data"]) for e in short_events] == [(1, "1"), (2, "2")]
        assert short_job not in db._transcripts._offsets[db._transcripts._stripe(short_job)]

        unterminated_job = _create_job(db, "job-unterminated")
        db.stream_path(unterminated_job).write_bytes(
            b'{"kind": "text", "data": "1"}\n'
            b'{"kind": "text", "data": "2"}'
        )
        _commit(db, unterminated_job, 2)

        unterminated_events = db.tail_stream(unterminated_job, 3)
        assert [(e["seq"], e["data"]) for e in unterminated_events] == [(1, "1"), (2, "2")]
        assert unterminated_job not in db._transcripts._offsets[db._transcripts._stripe(unterminated_job)]
    finally:
        db.close()


def test_tail_stream_cache_update_replaces_older_entry_and_keeps_newer_entry(tmp_path: Path) -> None:
    db = Database(tmp_path / "refract.db")
    try:
        job_id = _create_job(db)
        db.append_stream(job_id, [{"kind": "text", "data": f"evt-{i}"} for i in range(1, 11)])
        stripe = db._transcripts._stripe(job_id)
        actual_offset = db.stream_path(job_id).stat().st_size

        # Stale entry older than committed gets refreshed after scan.
        db._transcripts._offsets[stripe][job_id] = (3, 10)
        events = db.tail_stream(job_id, 3)
        assert [e["seq"] for e in events] == [8, 9, 10]
        assert db._transcripts._offsets[stripe][job_id] == (10, actual_offset)

        # Newer entry from append (beyond _MAX_TAIL_SKIP) is preserved when a smaller snapshot scans.
        newer = (100, actual_offset + 4096)
        db._transcripts._offsets[stripe][job_id] = newer
        snapshot_events = db.tail_stream(job_id, 3, committed=10)
        assert [e["seq"] for e in snapshot_events] == [8, 9, 10]
        assert db._transcripts._offsets[stripe][job_id] == newer
    finally:
        db.close()
