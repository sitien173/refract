"""The e2e seed: its rows, its files, and what the server under test reads back from them."""

from __future__ import annotations

import ast
import sqlite3
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

from tests.contract.conftest import ContractDaemon
from tests.e2e import serve_seeded
from tests.e2e.serve_seeded import (
    SEEDED_BOARD_JOB_ID,
    SEEDED_BOARD_SLUG,
    SEEDED_STEPS,
    SEEDED_STEPS_JOB_ID,
    SEEDED_WORKER_SESSION_ID,
    seed,
)
from tests.harness import refract_command


def _counts_by_reason(connection: sqlite3.Connection, since: str) -> dict[str, int]:
    """Attempts of daemon jobs started at or after since, counted by reason, as the Insights query counts them."""
    rows = connection.execute(
        "SELECT a.reason, COUNT(*) FROM attempts a LEFT JOIN jobs j ON j.id = a.job_id"
        " WHERE a.started_at >= ? AND COALESCE(j.owner, 'daemon') != 'host' GROUP BY a.reason ORDER BY a.reason",
        (since,),
    ).fetchall()
    return {row[0]: row[1] for row in rows}


def _latest_steps(connection: sqlite3.Connection, job_id: str) -> Any:
    import json

    row = connection.execute(
        "SELECT steps FROM attempts WHERE job_id = ? ORDER BY seq DESC LIMIT 1", (job_id,)
    ).fetchone()
    return None if row is None or row[0] is None else json.loads(row[0])


def test_old_seed_attempt_counts_only_in_the_30_day_window(tmp_path: Path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    connection.row_factory = sqlite3.Row
    now = datetime.now(UTC)
    in_7_days = _counts_by_reason(connection, (now - timedelta(days=7)).isoformat())
    in_30_days = _counts_by_reason(connection, (now - timedelta(days=30)).isoformat())
    # 101 seeded jobs and the seeded board worker job; the host job is not counted.
    assert in_7_days == {"initial": 102}
    assert in_30_days == {"initial": 103}
    session = connection.execute(
        "SELECT backend_session_id FROM attempts WHERE job_id = ?", (SEEDED_BOARD_JOB_ID,)
    ).fetchone()[0]
    assert session == SEEDED_WORKER_SESSION_ID


def test_seed_writes_steps_for_one_e2e_job_only(tmp_path: Path) -> None:
    seed(tmp_path)
    connection = sqlite3.connect(tmp_path / "refract.db")
    assert _latest_steps(connection, SEEDED_STEPS_JOB_ID) == SEEDED_STEPS
    assert _latest_steps(connection, "e2e-seed-042") is None
    assert SEEDED_STEPS_JOB_ID == "e2e-seed-098"


def test_serve_seeded_imports_no_refract_module() -> None:
    """The seed must run against any server under test, so serve_seeded.py reads no refract code."""
    tree = ast.parse(Path(serve_seeded.__file__).read_text(encoding="utf-8"))
    imported = [
        node
        for node in ast.walk(tree)
        if (isinstance(node, ast.Import) and any(alias.name.split(".")[0] == "refract" for alias in node.names))
        or (isinstance(node, ast.ImportFrom) and (node.module or "").split(".")[0] == "refract")
    ]
    assert imported == []


def test_serve_seeded_starts_the_server_without_quota_probes_and_update_checks(monkeypatch: Any) -> None:
    captured: dict[str, Any] = {}

    class FakeChild:
        def poll(self) -> int:
            return 0

        def wait(self, timeout: float | None = None) -> int:
            return 0

    def fake_popen(cmd: list[str], *, cwd: Any = None, env: dict[str, str]) -> FakeChild:
        captured.update(cmd=cmd, env=env)
        return FakeChild()

    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "1")
    monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", "0")
    monkeypatch.setattr(serve_seeded, "seed", lambda _home: None)
    monkeypatch.setattr(serve_seeded, "install_launcher", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.signal, "signal", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.subprocess, "Popen", fake_popen)

    serve_seeded.main()

    prefix = refract_command()
    assert captured["cmd"][: len(prefix) + 1] == [*prefix, "serve"]
    assert captured["env"]["REFRACT_QUOTA_PROBE"] == "0"
    assert captured["env"]["REFRACT_NO_UPDATE_CHECK"] == "1"


def test_the_server_under_test_opens_the_seeded_home_and_reads_it_back(tmp_path: Path) -> None:
    daemon = ContractDaemon(tmp_path)
    seed(daemon.home)
    try:
        daemon.start()
        stepped = daemon.http_request("GET", f"/dashboard/api/jobs/{SEEDED_STEPS_JOB_ID}").json()
        plain = daemon.http_request("GET", "/dashboard/api/jobs/e2e-seed-042").json()
        listed = daemon.http_request("GET", "/dashboard/api/boards").json()["boards"]
        [summary] = [item for item in listed if item["slug"] == SEEDED_BOARD_SLUG]
        board = daemon.http_request("GET", f"/dashboard/api/boards/{summary['id']}").json()
    finally:
        daemon.stop()
    assert stepped["steps"] == SEEDED_STEPS
    assert plain["id"] == "e2e-seed-042" and plain["steps"] is None
    assert board["board"]["revision"] == 4
    assert board["board"]["claims"] == {"1": ["src/app.py"], "2": ["NOTES.md"]}
    assert [item["label"] for item in board["checkpoints"]] == ["base", "accepted"]
