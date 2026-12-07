import asyncio
from dataclasses import replace

import pytest

from refract.config import DaemonConfig
from refract.runtime import Runtime


def test_retention_prunes_content_at_7_days_and_rows_at_365_days(tmp_path):
    from datetime import datetime, timedelta, timezone

    runtime = Runtime(DaemonConfig(home=tmp_path))
    database = runtime.database
    try:
        database.upsert_project(project_id="p", root="/p")
        for job_id in ("eight-days", "four-hundred-days"):
            database.create_job(
                job_id=job_id, project_id="p", agent="consult", profile="p",
                prompt="hello", plan_json="{}", session=job_id,
            )
            database.start_job(job_id)
            attempt_id = database.begin_attempt(job_id, "primary", "initial")
            assert attempt_id is not None
            database.update_attempt_steps(
                attempt_id, [{"title": "Run step", "status": "done"}]
            )
            database.finish_job(job_id, "succeeded", target="primary")
        now = datetime.now(timezone.utc)
        eight_days = (now - timedelta(days=8)).isoformat()
        four_hundred_days = (now - timedelta(days=400)).isoformat()
        with database._connection:
            database._connection.execute(
                "UPDATE jobs SET updated_at=? WHERE id IN ('eight-days', 'four-hundred-days')",
                (eight_days,),
            )
            database._connection.execute(
                "UPDATE jobs SET updated_at=? WHERE id='four-hundred-days'", (four_hundred_days,),
            )

        runtime.prune_retained_transcripts()

        eight = database.job_record("eight-days")
        assert eight is not None
        assert eight["content_pruned"] == 1
        assert eight["prompt"] is None
        assert database.job_steps("eight-days") is None
        assert all(row["steps"] is None for row in database.job_attempts("eight-days"))
        assert database.job_record("four-hundred-days") is None
    finally:
        database.close()


def test_lifecycle_retention_preserves_active_and_recent_jobs(tmp_path):
    runtime = Runtime(DaemonConfig(home=tmp_path))
    db = runtime.database
    try:
        db.upsert_project(project_id="p", root="/p")
        for name in ["old", "recent", "active"]:
            db.create_job(job_id=name, project_id="p", agent="consult", profile="p",
                          prompt="hello", plan_json="{}", session="k")
            db.start_job(name)
            attempt_id = db.begin_attempt(name, "primary", "initial")
            assert attempt_id is not None
            db.update_attempt_steps(
                attempt_id, [{"title": f"Step for {name}", "status": "in_progress"}]
            )
            if name != "active":
                db.finish_job(name, "succeeded", target="primary")
            with db._connection:
                if name != "recent":
                    db._connection.execute("UPDATE jobs SET updated_at='2000-01-01' WHERE id=?", (name,))
        for name in ["old", "recent", "active"]:
            db.append_stream(name, [{"attempt": 1, "kind": "assistant_message", "data": {"text": "hello"}}])
        runtime.prune_retained_transcripts()
        assert db.job("old") is None
        assert not db.stream_path("old").exists()
        assert db.job("recent") is not None
        assert db.stream_path("recent").exists()
        assert db.job_steps("recent") == [{"title": "Step for recent", "status": "in_progress"}]
        assert db.job("active") is not None
        assert db.stream_path("active").exists()
        assert db.job_steps("active") == [{"title": "Step for active", "status": "in_progress"}]
    finally:
        db.close()


@pytest.mark.asyncio
async def test_periodic_retention_retries_and_stops_on_close(tmp_path, monkeypatch):
    import refract.scheduling.retention as runtime_module

    runtime = Runtime(DaemonConfig(home=tmp_path))
    monkeypatch.setattr(runtime_module, "RETENTION_INTERVAL_S", 0.001)
    calls = 0
    retried = asyncio.Event()

    def prune():
        nonlocal calls
        calls += 1
        if calls == 2:
            raise OSError("temporary failure")
        if calls >= 3:
            retried.set()
        return 0

    monkeypatch.setattr(runtime, "prune_retained_transcripts", prune)
    await runtime.start()
    task = runtime.retention.task
    try:
        await asyncio.wait_for(retried.wait(), 2)
    finally:
        await runtime.close()
    assert task.done()
    assert runtime.retention.task is None


