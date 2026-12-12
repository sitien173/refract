"""Tests for ProgressBoard, progress hub signals, and Runtime progress expiry."""

from __future__ import annotations

import asyncio
from datetime import datetime
from pathlib import Path

import pytest

from refract.scheduling import progress as progress_mod
from refract.scheduling.hub import KINDS, Hub
from refract.scheduling.progress import ProgressBoard
from tests.orchestration_helpers import config as make_config


def _steps(*statuses: str) -> list[dict[str, str]]:
    return [{"title": f"Step {idx + 1}", "status": status} for idx, status in enumerate(statuses)]


@pytest.mark.asyncio
async def test_hub_progress_signal_wakes_unfiltered_subscribers_not_job_waiters() -> None:
    assert "progress" in KINDS
    hub = Hub()
    with hub.subscribe() as overview_sub, hub.subscribe({"job-1"}) as job_sub:
        hub.publish("", "progress")
        assert await overview_sub.wait(1.0)
        assert overview_sub.drain() == [("", "progress")]
        assert not await job_sub.wait(0.02)
        assert job_sub.drain() == []


def test_progress_board_last_update_wins_and_orders_newest_first() -> None:
    board = ProgressBoard()
    board.publish("/repo/a", "Phase 1", _steps("in_progress", "pending"), now=100.0)
    board.publish("/repo/b", "Phase 2", _steps("done", "in_progress"), now=110.0)
    board.publish("/repo/a", "Phase 1 updated", _steps("done", "in_progress"), now=120.0)

    items = board.snapshots(now=125.0)
    assert [item["repo_root"] for item in items] == ["/repo/a", "/repo/b"]

    first = items[0]
    assert set(first.keys()) == {
        "repo_root",
        "title",
        "steps",
        "first_seen_at",
        "updated_at",
        "finished_at",
    }
    assert first["title"] == "Phase 1 updated"
    assert first["steps"] == _steps("done", "in_progress")
    assert first["finished_at"] is None
    first_seen = datetime.fromisoformat(first["first_seen_at"])
    updated = datetime.fromisoformat(first["updated_at"])
    assert (updated - first_seen).total_seconds() == pytest.approx(20.0)


def test_progress_board_finished_rules_and_expiry() -> None:
    board = ProgressBoard()

    # Failed step is not finished.
    board.publish("/repo/a", "With failure", _steps("done", "failed"), now=100.0)
    snap = board.snapshots(now=1000.0)[0]
    assert snap["finished_at"] is None

    # All done or skipped marks finished_at.
    board.publish("/repo/a", "All done", _steps("done", "skipped"), now=1100.0)
    snap = board.snapshots(now=1100.0)[0]
    assert snap["finished_at"] is not None
    finished_iso = snap["finished_at"]

    # Identical finished resend preserves finished_at.
    board.publish("/repo/a", "All done", _steps("done", "skipped"), now=1200.0)
    snap = board.snapshots(now=1200.0)[0]
    assert snap["finished_at"] == finished_iso

    # Still present before 600s from original finished_at; gone at 600s.
    assert len(board.snapshots(now=1699.9)) == 1
    assert board.snapshots(now=1700.0) == []


def test_progress_board_new_unfinished_list_clears_finished_at() -> None:
    board = ProgressBoard()
    board.publish("/repo/a", "Wave 1", _steps("done"), now=100.0)
    assert board.snapshots(now=100.0)[0]["finished_at"] is not None

    board.publish("/repo/a", "Wave 2", _steps("in_progress", "pending"), now=200.0)
    snap = board.snapshots(now=900.0)[0]
    assert snap["title"] == "Wave 2"
    assert snap["finished_at"] is None


@pytest.mark.asyncio
async def test_runtime_progress_publishes_signal_expires_and_ignores_stale_expiry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from refract.runtime import Runtime

    monkeypatch.setattr(progress_mod, "EXPIRY_SECONDS", 0.05)
    runtime = Runtime(make_config(tmp_path / "home"))
    await runtime.start()
    try:
        with runtime.hub.subscribe() as sub:
            runtime.publish_progress("/repo/one", "Run 1", _steps("done"))
            assert await sub.wait(1.0)
            assert ("", "progress") in sub.drain()
            sub.clear()

            # Replace quickly with an unfinished list before the 50ms expiry fires.
            runtime.publish_progress("/repo/one", "Run 2", _steps("in_progress"))
            assert await sub.wait(1.0)
            sub.drain()
            sub.clear()

            # Wait past the original expiry; replacement must remain intact and no expiry fires.
            await asyncio.sleep(0.08)
            snaps = runtime.progress_board.snapshots()
            assert len(snaps) == 1
            assert snaps[0]["title"] == "Run 2"
            assert snaps[0]["finished_at"] is None
            assert sub.drain() == []

            # Now finish Run 2 and wait for automatic expiry + hub signal.
            runtime.publish_progress("/repo/one", "Run 2", _steps("done", "skipped"))
            assert await sub.wait(1.0)
            sub.drain()
            sub.clear()

            assert await sub.wait(1.0)
            assert ("", "progress") in sub.drain()
            assert runtime.progress_board.snapshots() == []
    finally:
        await runtime.close()


def test_progress_board_normalizes_repo_keys_case_and_slashes() -> None:
    board = ProgressBoard()
    board.publish("C:\\Work\\Repo", "First", _steps("pending"), now=10.0)
    board.publish("C:/Work/Repo", "Second", _steps("done"), now=20.0)

    items = board.snapshots(now=25.0)
    assert len(items) == 1
    assert items[0]["title"] == "Second"


def test_runtime_publish_progress_without_running_loop(tmp_path: Path) -> None:
    from refract.runtime import Runtime

    runtime = Runtime(make_config(tmp_path / "home"))
    runtime.publish_progress("/repo/offline", "Run offline", _steps("done"), now=50.0)
    snaps = runtime.progress_board.snapshots(now=55.0)
    assert len(snaps) == 1
    assert snaps[0]["title"] == "Run offline"


def test_progress_board_restarts_first_seen_at_for_new_run_and_keeps_on_resend() -> None:
    board = ProgressBoard()

    # Initial publish during a run sets first_seen_at; subsequent in-run updates keep it.
    board.publish("/repo/a", "Run 1", _steps("in_progress", "pending"), now=100.0)
    board.publish("/repo/a", "Run 1", _steps("done", "in_progress"), now=120.0)
    snap = board.snapshots(now=120.0)[0]
    first_run_start = snap["first_seen_at"]
    assert snap["updated_at"] != first_run_start

    # Completing the run keeps first_seen_at from the start of Run 1.
    board.publish("/repo/a", "Run 1", _steps("done", "done"), now=150.0)
    snap = board.snapshots(now=150.0)[0]
    assert snap["first_seen_at"] == first_run_start
    finished_iso = snap["finished_at"]
    assert finished_iso is not None

    # Identical finished resend keeps both first_seen_at and finished_at.
    board.publish("/repo/a", "Run 1", _steps("done", "done"), now=180.0)
    snap = board.snapshots(now=180.0)[0]
    assert snap["first_seen_at"] == first_run_start
    assert snap["finished_at"] == finished_iso

    # New unfinished publish after a finished run restarts first_seen_at.
    board.publish("/repo/a", "Run 2", _steps("in_progress", "pending"), now=220.0)
    snap = board.snapshots(now=220.0)[0]
    assert snap["first_seen_at"] == snap["updated_at"]
    assert snap["first_seen_at"] != first_run_start
    assert snap["finished_at"] is None

    # Finishing Run 2, then publishing a different finished run also restarts first_seen_at.
    board.publish("/repo/a", "Run 2", _steps("done", "done"), now=250.0)
    run2_start = board.snapshots(now=250.0)[0]["first_seen_at"]
    board.publish("/repo/a", "Run 3", _steps("done"), now=300.0)
    snap = board.snapshots(now=300.0)[0]
    assert snap["first_seen_at"] == snap["updated_at"]
    assert snap["first_seen_at"] != run2_start


def test_progress_board_roots_does_not_prune_expired_entry() -> None:
    board = ProgressBoard()
    board.publish("/repo/a", "Run", _steps("done"), now=100.0)
    target = board.expiry_target("/repo/a")
    assert target is not None
    version, finished_at = target
    expired_at = finished_at + progress_mod.EXPIRY_SECONDS + 1.0

    assert board.roots() == ["/repo/a"]
    assert board.expire_if_matching("/repo/a", version, expired_at) == (True, 0.0)
    assert board.roots() == []
