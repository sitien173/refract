"""Striped transcript locks and concurrent append safety."""

from __future__ import annotations

import json
import threading
from concurrent.futures import ThreadPoolExecutor

import pytest

from refract.store import jobs, schema, transcripts
from refract.store.pool import Pool


@pytest.fixture
def pool(tmp_path):
    path = tmp_path / "refract.db"
    schema.initialize(path)
    pool = Pool(path, size=4)
    with pool.transaction() as conn:
        jobs.upsert_project(conn, "p", "/p")
    yield pool
    pool.close()


def _make_job(pool: Pool, job_id: str) -> None:
    with pool.transaction() as conn:
        jobs.create(
            conn, job_id=job_id, project_id="p", agent="worker-implement",
            profile="balanced", prompt="hi", plan_json="{}", session="s",
        )


def _distinct_stripe_pair() -> tuple[str, str]:
    first = "job-a"
    first_stripe = hash(first) % 16
    for index in range(100):
        candidate = f"job-b-{index}"
        if hash(candidate) % 16 != first_stripe:
            return first, candidate
    raise AssertionError("could not find two job IDs in distinct stripes")


def test_transcripts_uses_16_striped_locks_keyed_by_job_hash(tmp_path):
    store = transcripts.Transcripts(tmp_path / "streams", tmp_path / "results")
    job_a, job_b = _distinct_stripe_pair()

    assert not hasattr(store, "_lock")
    locks = getattr(store, "_locks", ())
    assert len(locks) == 16
    assert len({id(lock) for lock in locks}) == 16
    assert store._lock_for(job_a) is locks[hash(job_a) % 16]
    assert store._lock_for(job_b) is locks[hash(job_b) % 16]
    assert store._lock_for(job_a) is not store._lock_for(job_b)


def test_different_stripe_appends_do_not_block_each_other(pool, tmp_path, monkeypatch):
    job_a, job_b = _distinct_stripe_pair()
    _make_job(pool, job_a)
    _make_job(pool, job_b)
    store = transcripts.Transcripts(tmp_path / "streams", tmp_path / "results")

    entered = threading.Barrier(2, timeout=1.0)
    original = store._committed_offset

    def synchronized_offset(path, committed):
        entered.wait()
        return original(path, committed)

    monkeypatch.setattr(store, "_committed_offset", synchronized_offset)

    def append_one(job_id: str) -> None:
        store.append(pool.connection, job_id, [{"job": job_id, "n": 0}])

    with ThreadPoolExecutor(max_workers=2) as workers:
        f1 = workers.submit(append_one, job_a)
        f2 = workers.submit(append_one, job_b)
        f1.result(timeout=5)
        f2.result(timeout=5)

    for job_id in (job_a, job_b):
        events, last, more = store.read(pool.connection, job_id, after=0, limit=10)
        assert ([e["job"] for e in events], last, more) == ([job_id], 1, False)


def test_concurrent_appends_to_two_jobs_stay_correct(pool, tmp_path):
    job_a, job_b = _distinct_stripe_pair()
    _make_job(pool, job_a)
    _make_job(pool, job_b)
    store = transcripts.Transcripts(tmp_path / "streams", tmp_path / "results")
    start = threading.Barrier(2, timeout=5.0)

    def worker(job_id: str) -> None:
        start.wait()
        for seq in range(50):
            store.append(pool.connection, job_id, [{"job": job_id, "n": seq}])

    with ThreadPoolExecutor(max_workers=2) as workers:
        f1 = workers.submit(worker, job_a)
        f2 = workers.submit(worker, job_b)
        f1.result(timeout=15)
        f2.result(timeout=15)

    for job_id in (job_a, job_b):
        record = jobs.record(pool.connection, job_id)
        assert record is not None and record["events_committed"] == 50
        events, last, more = store.read(pool.connection, job_id, after=0, limit=100)
        assert (last, more) == (50, False)
        assert [(e["seq"], e["job"], e["n"]) for e in events] == [(i + 1, job_id, i) for i in range(50)]
        raw_lines = store.stream_path(job_id).read_text(encoding="utf-8").splitlines()
        assert len(raw_lines) == 50
        assert [json.loads(line)["n"] for line in raw_lines] == list(range(50))


def test_concurrent_appends_to_same_job_and_remove_stay_safe(pool, tmp_path):
    _make_job(pool, "shared-job")
    store = transcripts.Transcripts(tmp_path / "streams", tmp_path / "results")
    start = threading.Barrier(2, timeout=5.0)

    def worker(tag: str) -> None:
        start.wait()
        for index in range(40):
            store.append(pool.connection, "shared-job", [{"tag": tag, "n": index}])

    with ThreadPoolExecutor(max_workers=2) as workers:
        f1 = workers.submit(worker, "t1")
        f2 = workers.submit(worker, "t2")
        f1.result(timeout=15)
        f2.result(timeout=15)

    record = jobs.record(pool.connection, "shared-job")
    assert record is not None and record["events_committed"] == 80
    events, last, more = store.read(pool.connection, "shared-job", after=0, limit=100)
    assert (last, more) == (80, False)
    seen = {(e["tag"], e["n"]) for e in events}
    expected = {(tag, i) for tag in ("t1", "t2") for i in range(40)}
    assert seen == expected

    store.remove("shared-job")
    assert not store.stream_path("shared-job").exists()
    assert not any("shared-job" in bucket for bucket in store._offsets)
