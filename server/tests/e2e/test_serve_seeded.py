"""The e2e fixture seeds the old job's attempt outside the 7 day Insights window."""

from __future__ import annotations

import json
import sqlite3
from datetime import datetime, timedelta, timezone

from refract.config import load_config
from refract.runner.planning import parse_execution_plan
from refract.store import attempts
from refract.store.database import Database
from tests.e2e.serve_seeded import seed, write_config


def test_old_seed_attempt_counts_only_in_the_30_day_window(tmp_path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    connection.row_factory = sqlite3.Row
    now = datetime.now(timezone.utc)
    in_7_days = attempts.counts_by_reason(connection, (now - timedelta(days=7)).isoformat())
    in_30_days = attempts.counts_by_reason(connection, (now - timedelta(days=30)).isoformat())
    assert in_7_days == {"initial": 101}
    assert in_30_days == {"initial": 102}


def test_seed_creates_twenty_active_live_jobs_and_valid_live_config(tmp_path) -> None:
    seed(tmp_path)
    write_config(tmp_path)
    db = Database(tmp_path / "refract.db")
    try:
        active, next_cursor = db.job_summaries(active=True, limit=200)
        assert next_cursor is None
        assert len(active) >= 20
        assert all(job["state"] in {"queued", "running"} for job in active)

        records = [db.job_record(job["id"]) for job in active]
        assert all(record is not None for record in records)
        for record in records:
            plan = parse_execution_plan(json.loads(record["plan_json"]))
            assert plan.selection.targets == ("e2e-live",)

        ask_jobs = [record for record in records if "E2E_ASK:" in (record["prompt"] or "")]
        block_jobs = [record for record in records if "E2E_MODE=block" in (record["prompt"] or "")]
        assert len(ask_jobs) == 1
        assert len(block_jobs) >= 19
        # All blocking jobs share one session so only one occupies a worker slot while the rest stay queued.
        assert len({record["session"] for record in block_jobs}) == 1
        assert ask_jobs[0]["session"] != block_jobs[0]["session"]
    finally:
        db.close()

    config = load_config(tmp_path / "config.toml")
    assert config.max_jobs >= 4
    assert config.ask_timeout_s >= 300
    assert any(target.id == "e2e-live" for target in config.targets)
