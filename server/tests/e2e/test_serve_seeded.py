"""The e2e fixture seeds the old job's attempt outside the 7 day Insights window and steps on one job."""

from __future__ import annotations

import sqlite3
from datetime import datetime, timedelta, timezone
from pathlib import Path

from refract.store import attempts
from refract.store.database import Database
from tests.e2e.serve_seeded import seed


def test_old_seed_attempt_counts_only_in_the_30_day_window(tmp_path: Path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    connection.row_factory = sqlite3.Row
    now = datetime.now(timezone.utc)
    in_7_days = attempts.counts_by_reason(connection, (now - timedelta(days=7)).isoformat())
    in_30_days = attempts.counts_by_reason(connection, (now - timedelta(days=30)).isoformat())
    assert in_7_days == {"initial": 101}
    assert in_30_days == {"initial": 102}


def test_seed_writes_steps_for_one_e2e_job_only(tmp_path: Path) -> None:
    seed(tmp_path)
    database = Database(tmp_path / "refract.db")
    try:
        assert database.job_steps("e2e-seed-098") == [
            {"title": "Inspect current schema", "status": "done"},
            {"title": "Implement live checklist", "status": "in_progress"},
            {"title": "Skip optional benchmark", "status": "skipped"},
            {"title": "Check fallback route", "status": "failed"},
            {"title": "Build dashboard bundle", "status": "pending"},
        ]
        assert database.job_steps("e2e-seed-042") is None
    finally:
        database.close()
