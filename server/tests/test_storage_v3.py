"""Storage contract through the facade: schema v3, old-database retirement, token columns, result files."""

from __future__ import annotations

import json
import os
import shutil
import sqlite3
import uuid
from contextlib import closing
from pathlib import Path

import pytest

from refract.store import schema
from refract.store.database import Database

V3_TABLES = {
    "projects", "jobs", "attempts", "questions", "session_routes", "backend_sessions", "target_health",
    "boards", "phases", "posts", "mentions", "board_reads", "claims", "checkpoints", "board_debt",
    "workspaces", "pulls",
}
V3_COLUMNS = {
    "projects": {"id", "root", "created_at"},
    "jobs": {
        "id", "project_id", "agent", "profile", "target_pin", "session", "fresh", "from_job", "prompt", "state",
        "failure_kind", "error", "next_target", "result", "events_committed", "content_pruned", "pgid", "plan_json",
        "created_at", "started_at", "finished_at", "updated_at", "dismissed", "board_id", "phase", "owner",
        "workspace_root", "session_key",
    },
    "attempts": {
        "id", "job_id", "seq", "reason", "target", "backend", "model", "state", "failure_kind", "replay_safe",
        "started_at", "finished_at", "duration_ms", "tok_context_used", "tok_context_window", "tok_input",
        "tok_output", "tok_cache_read", "tok_cache_write", "steps", "reasoning", "new_session",
        "backend_session_id",
    },
    "questions": {"id", "job_id", "attempt_id", "text", "state", "answer", "asked_at", "answered_at"},
    "session_routes": {"project_id", "session", "agent", "sticky_target", "updated_at"},
    "backend_sessions": {"project_id", "session", "agent", "target_key", "backend_session_id", "updated_at"},
    "target_health": {
        "target_id", "consecutive_failures", "circuit_open_until", "last_success_at", "cooldown_s", "probe_job_id",
    },
    "phases": {
        "board_id", "number", "title", "status", "files_json", "depends_json", "base_checkpoint", "impl_checkpoint",
        "impl_job", "review_job", "updated_at", "summary", "spec_status", "quality_status",
    },
    "posts": {"id", "board_id", "phase", "author_kind", "author_job_id", "kind", "body", "created_at"},
    "checkpoints": {"id", "board_id", "phase", "label", "manifest_sha", "files", "bytes", "created_at", "source", "paths"},
    "board_debt": {"id", "board_id", "phase", "item", "owner", "created_at"},
    "workspaces": {"id", "board_id", "phase", "root", "base_checkpoint", "state", "created_at", "updated_at"},
    "pulls": {"board_id", "consumer_phase", "producer_phase", "checkpoint_id", "created_at"},
}
TOKEN_COLUMNS = ("tok_context_used", "tok_context_window", "tok_input", "tok_output", "tok_cache_read", "tok_cache_write")


def _tables(path: Path) -> set[str]:
    with sqlite3.connect(path) as connection:
        rows = connection.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'").fetchall()
    return {row[0] for row in rows}


def _columns(path: Path, table: str) -> set[str]:
    with sqlite3.connect(path) as connection:
        return {row[1] for row in connection.execute(f"PRAGMA table_info({table})").fetchall()}


def _crash_snapshot(source_dir: Path, target: Path) -> None:
    """Copy a WAL database with uncheckpointed rows and live -wal and -shm files, as a crashed v2 daemon leaves it."""
    source = source_dir / "legacy.db"
    writer = sqlite3.connect(source)
    writer.execute("PRAGMA journal_mode=WAL")
    writer.execute("PRAGMA wal_autocheckpoint=0")
    writer.execute("CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT)")
    writer.executemany("INSERT INTO events(kind) VALUES (?)", [("a",), ("b",), ("c",)])
    writer.execute("PRAGMA user_version=16")
    writer.commit()
    for suffix in ("", "-wal", "-shm"):
        shutil.copyfile(f"{source}{suffix}", f"{target}{suffix}")
    writer.close()


def _user_version(path: Path) -> int:
    with closing(sqlite3.connect(path)) as connection:
        return connection.execute("PRAGMA user_version").fetchone()[0]


def _new_job(database: Database, tmp_path: Path) -> str:
    project = database.upsert_project(project_id=str(uuid.uuid4()), root=tmp_path.as_posix())
    job_id = str(uuid.uuid4())
    database.create_job(
        job_id=job_id, project_id=project.id, agent="worker", profile="default",
        prompt="p", plan_json="{}", session="s",
    )
    return job_id


def test_old_database_is_renamed_with_wal_and_shm_and_fresh_schema_created(tmp_path: Path) -> None:
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    path = tmp_path / "refract.db"
    _crash_snapshot(scratch, path)
    original = {suffix: Path(f"{path}{suffix}").read_bytes() for suffix in ("", "-wal", "-shm")}

    Database(path)

    for suffix, content in original.items():
        assert Path(f"{path}.16.bak{suffix}").read_bytes() == content
    assert _tables(path) == V3_TABLES
    restored = tmp_path / "restored"
    restored.mkdir()
    for suffix in ("", "-wal", "-shm"):
        shutil.copyfile(f"{path}.16.bak{suffix}", restored / f"old.db{suffix}")
    with sqlite3.connect(restored / "old.db") as connection:
        assert connection.execute("SELECT COUNT(*) FROM events").fetchone()[0] == 3


def test_v1_database_is_reopened_untouched(tmp_path: Path) -> None:
    path = tmp_path / "refract.db"
    job_id = _new_job(Database(path), tmp_path)

    reopened = Database(path)

    assert not list(tmp_path.glob("*.bak*"))
    assert reopened.job_record(job_id) is not None


def test_newer_schema_database_is_renamed_with_its_bytes_intact(tmp_path: Path) -> None:
    path = tmp_path / "refract.db"
    with closing(sqlite3.connect(path)) as connection:
        connection.execute("CREATE TABLE future (id INTEGER)")
        connection.execute("PRAGMA user_version=999")
    before = path.read_bytes()

    Database(path).close()

    assert (tmp_path / "refract.db.999.bak").read_bytes() == before
    assert _user_version(path) == schema.SCHEMA_VERSION


def test_fresh_schema_has_exact_v3_tables_and_columns(tmp_path: Path) -> None:
    path = tmp_path / "refract.db"
    Database(path)

    assert _tables(path) == V3_TABLES
    for table, columns in V3_COLUMNS.items():
        assert _columns(path, table) == columns, table
    with closing(sqlite3.connect(path)) as connection:
        indexes = {row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='posts'")}
    assert indexes == {"posts_board_idx", "posts_result_job_idx"}


def test_finish_stores_flat_tokens_and_leaves_unknown_counters_null(tmp_path: Path) -> None:
    database = Database(tmp_path / "refract.db")
    known = _new_job(database, tmp_path)
    unknown = _new_job(database, tmp_path)

    database.finish_job(known, "succeeded", text="done", target="primary", model="m", duration_ms=12, tokens={"input": 5, "output": 7, "cache_read": 0})
    database.finish_job(unknown, "failed", target="primary", failure_kind="transient", error="boom")

    known_row = database.job_record(known)
    unknown_row = database.job_record(unknown)
    assert {column: known_row[column] for column in TOKEN_COLUMNS} == {
        "tok_context_used": None, "tok_context_window": None, "tok_input": 5,
        "tok_output": 7, "tok_cache_read": 0, "tok_cache_write": None,
    }
    assert all(unknown_row[column] is None for column in TOKEN_COLUMNS)
    assert (known_row["model"], known_row["duration_ms"], known_row["failure_kind"]) == ("m", 12, None)
    assert (unknown_row["failure_kind"], unknown_row["error"]) == ("transient", "boom")


def test_job_view_reads_result_text_from_result_file(tmp_path: Path) -> None:
    database = Database(tmp_path / "refract.db")
    job_id = _new_job(database, tmp_path)
    database.finish_job(job_id, "succeeded", text="full answer", target="primary")

    view = database.job_view(database.job_record(job_id))

    assert database.result_path(job_id).read_text(encoding="utf-8") == "full answer"
    assert view.result.text == "full answer"
    assert view.result.tokens == {"context_used": None, "context_window": None, "input": None, "output": None, "cache_read": None, "cache_write": None}


def test_stream_events_append_to_private_jsonl_file(tmp_path: Path) -> None:
    database = Database(tmp_path / "refract.db")
    job_id = _new_job(database, tmp_path)

    database.append_stream(job_id, [{"kind": "text", "data": {"text": "a"}}, {"kind": "text", "data": {"text": "b"}}])
    database.append_stream(job_id, [{"kind": "tool", "data": {"name": "c"}}])

    path = database.stream_path(job_id)
    assert path == tmp_path / "streams" / f"{job_id}.jsonl"
    # File modes are POSIX-only.
    assert os.name == "nt" or path.stat().st_mode & 0o777 == 0o600
    assert os.name == "nt" or (tmp_path / "streams").stat().st_mode & 0o777 == 0o700
    lines = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]
    assert [line["kind"] for line in lines] == ["text", "text", "tool"]
    assert not hasattr(database, "stream_tail")


def test_result_file_is_private_and_pruning_deletes_job_stream_and_result(tmp_path: Path) -> None:
    database = Database(tmp_path / "refract.db")
    job_id = _new_job(database, tmp_path)
    database.append_stream(job_id, [{"kind": "text", "data": {"text": "a"}}])
    database.finish_job(job_id, "succeeded", text="answer", target="primary")
    assert os.name == "nt" or database.result_path(job_id).stat().st_mode & 0o777 == 0o600  # file modes are POSIX-only

    database.prune_retention(content_before="9999-01-01T00:00:00Z", rows_before="9999-01-01T00:00:00Z")

    assert database.job_record(job_id) is None
    assert not database.stream_path(job_id).exists()
    assert not database.result_path(job_id).exists()


def test_fresh_database_reports_schema_v3(tmp_path: Path) -> None:
    path = tmp_path / "refract.db"
    Database(path).close()

    assert _user_version(path) == schema.SCHEMA_VERSION


def _line_scan(path: Path, committed: int, after: int, limit: int) -> tuple[list[dict], int, bool]:
    """The pre-cursor reader: scan from line 1 in text mode."""
    events: list[dict] = []
    last = after
    with path.open("r", encoding="utf-8", errors="replace") as handle:
        for seq, line in enumerate(handle, start=1):
            if seq > committed:
                break
            if seq <= after:
                continue
            if len(events) >= limit:
                return events, last, True
            try:
                payload = json.loads(line)
            except ValueError:
                payload = None
            events.append({**(payload if isinstance(payload, dict) else {"kind": "invalid", "data": {}}), "seq": seq})
            last = seq
    return events, last, False


def _transcript(tmp_path: Path, count: int = 25) -> tuple[Database, str]:
    database = Database(tmp_path / "refract.db")
    job_id = _new_job(database, tmp_path)
    database.append_stream(job_id, [{"kind": "text", "data": {"text": f"é{i}"}} for i in range(1, count + 1)])
    return database, job_id


@pytest.mark.parametrize("after", [0, 1, 7, 24, 25, 26, 99], ids=lambda n: f"after-{n}")
def test_read_stream_equals_line_scan_at_every_cursor(tmp_path: Path, after: int) -> None:
    database, job_id = _transcript(tmp_path)

    for limit in (1, 5, 500):
        events, last, more, _exists = database.read_stream(job_id, after, limit)
        assert (events, last, more) == _line_scan(database.stream_path(job_id), 25, after, limit)
        # A second read at the same cursor uses the cache and must agree.
        assert database.read_stream(job_id, after, limit)[:3] == (events, last, more)


def test_read_stream_pages_chain_through_cached_cursors(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 23)

    seen: list[int] = []
    after, more = 0, True
    while more:
        events, after, more, _exists = database.read_stream(job_id, after, 5)
        seen.extend(event["seq"] for event in events)

    assert seen == list(range(1, 24))


def test_read_stream_after_restart_scans_once_and_matches(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path)
    expected = _line_scan(database.stream_path(job_id), 25, 10, 5)
    database.close()

    reopened = Database(tmp_path / "refract.db")

    assert reopened.read_stream(job_id, 10, 5)[:3] == expected
    assert reopened.read_stream(job_id, 10, 5)[:3] == expected


def test_read_stream_after_remove_returns_nothing_and_drops_cursors(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path)
    database.read_stream(job_id, 0, 10)
    database._transcripts.remove(job_id)

    assert database.read_stream(job_id, 10, 5) == ([], 10, False, False)
    assert job_id not in database._transcripts._cursors


def test_read_stream_ignores_an_uncommitted_partial_tail(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 3)
    database.read_stream(job_id, 0, 2)
    with database.stream_path(job_id).open("ab") as handle:
        handle.write(b'{"kind": "text", "data": {"te')

    events, last, more, _exists = database.read_stream(job_id, 2, 500)

    assert [event["seq"] for event in events] == [3]
    assert (last, more) == (3, False)
    assert database.read_stream(job_id, 3, 500)[:3] == ([], 3, False)
    # The next append overwrites the partial tail and the cursor stays valid.
    database.append_stream(job_id, [{"kind": "text", "data": {"text": "next"}}])
    events, last, _more, _exists = database.read_stream(job_id, 3, 500)
    assert [(event["seq"], event["data"]["text"]) for event in events] == [(4, "next")]


def test_read_stream_maps_unparseable_lines_to_invalid(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 2)
    path = database.stream_path(job_id)
    path.write_bytes(b'{"kind": "text", "data": {}}\n\xff not json\n')

    events, _last, _more, _exists = database.read_stream(job_id, 0, 500)

    assert [event["kind"] for event in events] == ["text", "invalid"]


def test_read_stream_cache_hit_does_not_read_lines_before_the_cursor(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    database, job_id = _transcript(tmp_path, 1000)
    _events, cursor, _more, _exists = database.read_stream(job_id, 0, 900)
    assert cursor == 900
    lines_read = 0

    class Counting:
        def __init__(self, handle) -> None:
            self._handle = handle

        def __enter__(self):
            self._handle.__enter__()
            return self

        def __exit__(self, *exc):
            return self._handle.__exit__(*exc)

        def __iter__(self):
            return self

        def __next__(self):
            nonlocal lines_read
            line = next(self._handle)
            lines_read += 1
            return line

        def readline(self, *args):
            nonlocal lines_read
            line = self._handle.readline(*args)
            lines_read += 1
            return line

        def __getattr__(self, name):
            return getattr(self._handle, name)

    real_open = Path.open
    stream = database.stream_path(job_id)

    def counting_open(self: Path, *args, **kwargs):
        handle = real_open(self, *args, **kwargs)
        return Counting(handle) if self == stream else handle

    monkeypatch.setattr(Path, "open", counting_open)

    events, last, more, _exists = database.read_stream(job_id, cursor, 50)

    assert (events[0]["seq"], last, more) == (901, 950, True)
    assert lines_read <= 51  # the page plus the one line that proves there is more


def test_read_stream_keeps_no_cursors_for_a_finished_job(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path)
    database.read_stream(job_id, 0, 10)
    assert database._transcripts._cursors[job_id]

    database.finish_job(job_id, "succeeded", text="done", target="primary")
    events, last, more, _exists = database.read_stream(job_id, 10, 5)

    assert (events[0]["seq"], last, more) == (11, 15, True)
    assert job_id not in database._transcripts._cursors


def test_read_stream_keeps_at_most_eight_recent_cursors_per_job(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 100)

    for after in range(100):
        database.read_stream(job_id, after, 1)

    cursors = database._transcripts._cursors[job_id]
    assert len(cursors) <= 8
    assert sorted(cursors) == list(range(93, 101))
    # The latest cursors still hit: no line before the cursor is read.
    database.stream_path(job_id).write_bytes(b"")
    assert database.read_stream(job_id, 99, 5)[0] == []


def test_read_stream_does_not_cache_when_the_job_finishes_during_the_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    database, job_id = _transcript(tmp_path)
    transcripts = database._transcripts
    real_seek = transcripts._seek

    def seek_then_finish(*args):
        offset = real_seek(*args)
        database.finish_job(job_id, "succeeded", text="done", target="primary")
        return offset

    monkeypatch.setattr(transcripts, "_seek", seek_then_finish)

    events, last, _more, _exists = database.read_stream(job_id, 0, 10)

    assert (len(events), last) == (10, 10)
    assert job_id not in transcripts._cursors


def test_read_stream_rescans_when_the_file_was_replaced_under_a_cached_cursor(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 10)
    database.read_stream(job_id, 0, 5)
    path = database.stream_path(job_id)
    path.write_bytes(b"".join(
        json.dumps({"kind": "text", "data": {"text": "x" * (30 + 7 * i)}}).encode() + b"\n" for i in range(10)
    ))

    assert database.read_stream(job_id, 5, 500)[:3] == _line_scan(path, 10, 5, 500)


def test_read_stream_reads_never_take_the_append_lock(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path)

    with database._transcripts._lock_for(job_id):
        assert database.read_stream(job_id, 0, 5)[1] == 5
        assert database.read_stream(job_id, 5, 5)[1] == 10


@pytest.mark.parametrize("limit", [25, 24, 1], ids=lambda n: f"limit-{n}")
def test_read_stream_limit_equal_to_the_remaining_count(tmp_path: Path, limit: int) -> None:
    database, job_id = _transcript(tmp_path)
    after = 25 - limit

    events, last, more, _exists = database.read_stream(job_id, after, limit)

    assert ([event["seq"] for event in events], last, more) == (list(range(after + 1, 26)), 25, False)


def test_read_stream_501_events_page_at_limit_500(tmp_path: Path) -> None:
    database, job_id = _transcript(tmp_path, 501)

    first, last, more, _exists = database.read_stream(job_id, 0, 500)
    second, last_second, more_second, _exists = database.read_stream(job_id, last, 500)

    assert (len(first), last, more) == (500, 500, True)
    assert ([event["seq"] for event in second], last_second, more_second) == ([501], 501, False)
