"""Tests for refract workspace prune."""

from __future__ import annotations

import json
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import pytest

from tests.test_board_cli import FakeDaemon, Result, fake_daemon, run_cli

daemon = pytest.fixture(fake_daemon, name="daemon")

TOKEN = "daemon-secret-token"


def _entry(**fields: Any) -> dict[str, Any]:
    base = {
        "project_root": "/work/app", "board": "plan", "phase": 2, "state": "ready", "root": "/home/ws/abc123def456",
        "board_updated_at": "2026-12-01T10:00:00+00:00", "outcome": "would_remove", "detail": "",
    }
    return {**base, **fields}


def _daemon(daemon: FakeDaemon, tmp_path: Path, reply: Any, *, status: int = 200, running: bool = True) -> dict[str, str]:
    """A home whose daemon.json names the fake daemon, which answers the prune request with `reply`."""
    if running:
        content = {"token": TOKEN, "host": "127.0.0.1", "port": daemon.port, "pid": 1}
        (tmp_path / "daemon.json").write_text(json.dumps(content))
    daemon.reply = lambda _request: (status, reply)
    return {"REFRACT_HOME": str(tmp_path)}


def _sent(daemon: FakeDaemon) -> list[tuple[str, Any, str]]:
    return [(item.path, item.json(), item.headers["authorization"]) for item in daemon.requests]


def _reply(*entries: dict[str, Any]) -> bytes:
    return json.dumps({"workspaces": list(entries)}).encode("utf-8")


PATH = "/dashboard/api/workspaces/prune"
BEARER = f"Bearer {TOKEN}"


def _prune(env: dict[str, str], *argv: str) -> Result:
    return run_cli("workspace", "prune", *argv, env=env)


def test_a_dry_run_lists_each_workspace_sends_remove_false_and_prints_how_to_remove_them(daemon, tmp_path):
    env = _daemon(daemon, tmp_path, _reply(_entry(), _entry(project_root="/work/other", board="docs", phase=1, state="failed")))
    result = _prune(env)
    assert result.code == 0
    assert _sent(daemon) == [(PATH, {"older_than_days": 7, "remove": False}, BEARER)]
    lines = result.out.splitlines()
    assert lines[0].startswith("2 workspaces would be removed")
    assert lines[1].split("\t") == [
        "would remove", "/work/app", "plan", "2", "ready", "/home/ws/abc123def456", "2026-12-01T10:00:00+00:00",
    ]
    assert lines[2].split("\t")[1:5] == ["/work/other", "docs", "1", "failed"]
    assert lines[-1] == "Nothing was removed. Run refract workspace prune --older-than 7 --yes to remove them."


def test_yes_sends_remove_true_and_prints_the_result_of_each_workspace(daemon, tmp_path):
    env = _daemon(daemon, tmp_path, _reply(_entry(outcome="removed"), _entry(phase=3, outcome="removed")))
    result = _prune(env, "--yes")
    assert result.code == 0
    assert _sent(daemon)[0][1] == {"older_than_days": 7, "remove": True}
    lines = result.out.splitlines()
    assert [line.split("\t")[0] for line in lines[:-1]] == ["removed", "removed"]
    assert lines[-1] == "Removed 2 workspaces, skipped 0, blocked 0."


def test_older_than_sets_the_age_and_the_hint_repeats_it(daemon, tmp_path):
    result = _prune(_daemon(daemon, tmp_path, _reply(_entry())), "--older-than", "0")
    assert result.code == 0
    assert _sent(daemon)[0][1] == {"older_than_days": 0, "remove": False}
    assert result.out.splitlines()[-1].startswith("Nothing was removed. Run refract workspace prune --older-than 0 --yes")


def test_no_match_prints_a_clear_line_and_exits_zero(daemon, tmp_path):
    result = _prune(_daemon(daemon, tmp_path, _reply()))
    assert (result.code, result.out) == (
        0, "No workspaces to prune. No workspace that is not removed belongs to a board last updated 7 or more days ago.\n",
    )


def test_a_skipped_workspace_is_printed_with_its_reason_and_the_exit_code_stays_zero(daemon, tmp_path):
    reason = "A queued or running job of this phase needs the workspace."
    env = _daemon(daemon, tmp_path, _reply(_entry(outcome="skipped", detail=reason), _entry(phase=3, outcome="removed")))
    result = _prune(env, "--yes")
    assert result.code == 0
    lines = result.out.splitlines()
    assert lines[0].split("\t")[0] == "skipped" and lines[0].split("\t")[-1] == reason
    assert lines[-1] == "Removed 1 workspace, skipped 1, blocked 0."


def test_a_blocked_removal_is_printed_and_the_exit_code_is_one(daemon, tmp_path):
    env = _daemon(daemon, tmp_path, _reply(_entry(outcome="blocked", detail="A file is locked.")))
    result = _prune(env, "--yes")
    assert result.code == 1
    assert result.out.splitlines()[0].split("\t")[0] == "blocked" and "A file is locked." in result.out
    assert result.out.splitlines()[-1] == "Removed 0 workspaces, skipped 0, blocked 1."


@pytest.mark.parametrize("value", ["-1", "abc", "1.5", ""])
def test_older_than_needs_a_whole_number_of_zero_or_more(daemon, tmp_path, value):
    result = _prune(_daemon(daemon, tmp_path, _reply()), "--older-than", value)
    assert result.code == 2
    assert daemon.requests == []
    assert "--older-than" in result.err


def test_workspace_needs_a_subcommand(daemon, tmp_path):
    result = run_cli("workspace", env=_daemon(daemon, tmp_path, _reply()))
    assert result.code == 2
    assert daemon.requests == []


def test_no_daemon_file_exits_one_without_a_request(daemon, tmp_path):
    result = _prune(_daemon(daemon, tmp_path, _reply(), running=False), "--yes")
    assert (result.code, result.out) == (1, "")
    assert daemon.requests == []
    assert "daemon is not running" in result.err


@pytest.mark.parametrize(("status", "text"), [(None, "Cannot reach the Refract daemon"), (401, "HTTP 401")])
def test_a_failed_request_exits_one_and_never_prints_the_token(daemon, tmp_path, status, text):
    env = _daemon(daemon, tmp_path, {}, status=status or 200)
    if status is None:
        (tmp_path / "daemon.json").write_text(json.dumps({"token": TOKEN, "host": "127.0.0.1", "port": 1, "pid": 1}))
    result = _prune(env, "--yes")
    assert result.code == 1
    assert text in result.err
    assert TOKEN not in result.out + result.err


@pytest.mark.parametrize("raw", [b"not json", b"[]", b'{"workspaces": 3}', b'{"workspaces": [{"phase": 1}]}'])
def test_an_unreadable_reply_exits_one(daemon, tmp_path, raw):
    result = _prune(_daemon(daemon, tmp_path, raw))
    assert result.code == 1
    assert "unreadable" in result.err


# The CLI, the route, and the manager together


@pytest.mark.python_only
def test_the_command_removes_the_old_workspace_through_the_daemon_route_and_keeps_the_rest(monkeypatch, capsys, tmp_path):
    from starlette.applications import Starlette
    from starlette.testclient import TestClient

    from refract import cli, daemon_control
    from refract.api.http.common import DashboardState
    from refract.api.http.routes import register_dashboard_routes
    from tests.test_workspaces import Env

    def run(argv: list[str]) -> int:
        with pytest.raises(SystemExit) as exit_info:
            cli.main(argv)
        return int(exit_info.value.code or 0)

    env = Env(tmp_path)
    try:
        old_root = env.home / "ws" / "aaaaaaaaaaaa"
        new_root = env.home / "ws" / "bbbbbbbbbbbb"
        phases = [{"number": 1, "title": "P1", "files": [], "depends_on": []}]
        recent = env.database.create_board(env.project.id, "recent", phases)
        for board_id, phase, root in ((env.board_id, 1, old_root), (recent.id, 1, new_root)):
            root.mkdir(parents=True)
            (root / "f.txt").write_text("x", encoding="utf-8")
            workspace = env.database.create_workspace(board_id, phase, str(root), env.checkpoint)
            env.database.set_workspace_state(workspace.id, "ready")
        with env.database._pool.transaction() as conn:
            conn.execute(
                "UPDATE boards SET updated_at=? WHERE id=?",
                ((datetime.now(UTC) - timedelta(days=40)).isoformat(), env.board_id),
            )
        runtime = type("Runtime", (), {"database": env.database, "workspaces": env.manager()})()
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime, shutdown_token=TOKEN)))
        monkeypatch.setenv("REFRACT_HOME", str(tmp_path / "cli-home"))
        (tmp_path / "cli-home").mkdir()
        (tmp_path / "cli-home" / "daemon.json").write_text(json.dumps({"token": TOKEN, "host": "127.0.0.1", "port": 9123, "pid": 1}))
        with TestClient(app, base_url="http://127.0.0.1:9123", client=("127.0.0.1", 1234)) as client:
            def forward(token: str, host: str, port: int, path: str, payload: dict[str, Any], timeout: float) -> bytes:
                reply = client.post(path, json=payload, headers={"Authorization": f"Bearer {token}"})
                assert reply.status_code == 200, reply.text
                return reply.content

            monkeypatch.setattr(daemon_control, "post_json", forward)
            assert run(["workspace", "prune"]) == 0
            assert old_root.exists() and new_root.exists()
            assert "would remove" in capsys.readouterr().out
            assert run(["workspace", "prune", "--yes"]) == 0
        lines = capsys.readouterr().out.splitlines()
        assert lines[0].split("\t")[:5] == ["removed", env.root.as_posix(), "plan", "1", "ready"]
        assert not old_root.exists() and (new_root / "f.txt").is_file()
        assert env.database.workspace(env.board_id, 1).state == "removed"
        assert env.database.workspace(recent.id, 1).state == "ready"
    finally:
        env.database.close()
