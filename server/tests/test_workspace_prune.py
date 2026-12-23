"""Workspace prune: the manager method and the daemon route behind refract workspace prune."""

from __future__ import annotations

import json
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from tests.test_dashboard_api import api_request
from tests.test_workspaces import Env

pytestmark = pytest.mark.asyncio
TOKEN = "daemon-token"
ROUTE = "/dashboard/api/workspaces/prune"


@pytest.fixture
def env(tmp_path: Path):
    value = Env(tmp_path)
    yield value
    value.database.close()


def _workspace(env: Env, phase: int, *, board_id: str | None = None, state: str = "ready", under: Path | None = None) -> Path:
    """A workspace row and directory for a phase; the directory sits below home/ws unless `under` says otherwise."""
    board_id = board_id or env.board_id
    root = (under or env.home / "ws") / f"{board_id[:6]}-{phase:03d}"
    root.mkdir(parents=True)
    (root / "file.txt").write_text("workspace file\n", encoding="utf-8")
    workspace = env.database.create_workspace(board_id, phase, str(root), env.checkpoint)
    env.database.set_workspace_state(workspace.id, state)
    return root


def _age(env: Env, board_id: str, days: float) -> str:
    stamp = (datetime.now(UTC) - timedelta(days=days)).isoformat()
    with env.database._pool.transaction() as conn:
        conn.execute("UPDATE boards SET updated_at=? WHERE id=?", (stamp, board_id))
    return stamp


def _recent_board(env: Env) -> str:
    phases = [{"number": 1, "title": "P1", "files": [], "depends_on": []}]
    return env.database.create_board(env.project.id, "recent", phases).id


# Manager


async def test_a_dry_run_lists_each_old_workspace_and_removes_nothing(env: Env) -> None:
    root = _workspace(env, 1)
    stamp = _age(env, env.board_id, 10)
    entries = await env.manager().prune(7, remove=False)
    assert [(item.outcome, item.phase, item.state, item.board, item.root) for item in entries] == [
        ("would_remove", 1, "ready", "plan", str(root)),
    ]
    assert entries[0].project_root == env.root.as_posix()
    assert entries[0].board_updated_at == stamp
    assert (root / "file.txt").is_file()
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "ready"


async def test_prune_removes_the_workspaces_of_an_old_board_and_keeps_a_recent_board(env: Env) -> None:
    old = _workspace(env, 1)
    other = _workspace(env, 2, state="failed")
    _age(env, env.board_id, 30)
    recent_id = _recent_board(env)
    recent = _workspace(env, 1, board_id=recent_id)
    entries = await env.manager().prune(7, remove=True)
    assert sorted((item.phase, item.outcome) for item in entries) == [(1, "removed"), (2, "removed")]
    assert not old.exists() and not other.exists()
    assert (recent / "file.txt").is_file()
    states = {(item.board_id, item.phase): item.state for item in env.database.workspaces()}
    assert states == {(env.board_id, 1): "removed", (env.board_id, 2): "removed", (recent_id, 1): "ready"}


async def test_older_than_zero_takes_a_board_that_was_just_updated(env: Env) -> None:
    root = _workspace(env, 1)
    assert await env.manager().prune(7, remove=False) == []
    entries = await env.manager().prune(0, remove=True)
    assert [(item.outcome, item.phase) for item in entries] == [("removed", 1)]
    assert not root.exists()


@pytest.mark.parametrize("job_state", ["queued", "running"])
async def test_a_workspace_of_a_phase_with_an_active_job_is_skipped_with_the_reason(env: Env, job_state: str) -> None:
    busy = _workspace(env, 1)
    idle = _workspace(env, 2)
    _age(env, env.board_id, 30)
    env.database.create_job(
        job_id="job-1", project_id=env.project.id, agent="worker", profile="p", prompt="work", plan_json="{}",
        session="plan", board_id=env.board_id, phase=1,
    )
    if job_state == "running":
        assert env.database.start_job("job-1")
    entries = await env.manager().prune(7, remove=True)
    assert [(item.phase, item.outcome) for item in sorted(entries, key=lambda item: item.phase)] == [
        (1, "skipped"), (2, "removed"),
    ]
    assert "job" in entries[0].detail
    assert (busy / "file.txt").is_file() and not idle.exists()


async def test_a_workspace_of_a_finished_job_is_not_skipped(env: Env) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    env.database.create_job(
        job_id="job-1", project_id=env.project.id, agent="worker", profile="p", prompt="work", plan_json="{}",
        session="plan", board_id=env.board_id, phase=1,
    )
    assert env.database.start_job("job-1")
    with env.database._pool.transaction() as conn:
        conn.execute("UPDATE jobs SET state='succeeded' WHERE id='job-1'")
    entries = await env.manager().prune(7, remove=True)
    assert [item.outcome for item in entries] == ["removed"]
    assert not root.exists()


async def test_a_removed_workspace_is_not_listed(env: Env) -> None:
    _workspace(env, 1, state="removed")
    _age(env, env.board_id, 30)
    assert await env.manager().prune(0, remove=False) == []


async def test_a_workspace_in_the_removing_state_is_listed_and_retried(env: Env) -> None:
    root = _workspace(env, 1, state="removing")
    _age(env, env.board_id, 30)
    entries = await env.manager().prune(7, remove=True)
    assert [(item.state, item.outcome) for item in entries] == [("removing", "removed")]
    assert not root.exists()


async def test_a_root_outside_the_workspace_directory_is_refused_and_left_alone(env: Env, tmp_path: Path) -> None:
    outside = _workspace(env, 1, under=tmp_path / "elsewhere")
    _age(env, env.board_id, 30)
    entries = await env.manager().prune(7, remove=True)
    assert [item.outcome for item in entries] == ["blocked"]
    assert entries[0].detail
    assert (outside / "file.txt").is_file()


async def test_a_locked_workspace_is_blocked_and_stays_in_the_removing_state(env: Env, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    manager = env.manager(remove_retries=0, remove_delay_s=0)

    def locked(_path: Path) -> None:
        raise PermissionError("locked")

    monkeypatch.setattr(manager, "_rmtree", locked)
    entries = await manager.prune(7, remove=True)
    assert [item.outcome for item in entries] == ["blocked"]
    workspace = env.database.workspace(env.board_id, 1)
    assert workspace is not None and workspace.state == "removing"
    assert (root / "file.txt").is_file()


# Route


class Daemon:
    def __init__(self, env: Env) -> None:
        self.manager = env.manager()
        runtime = SimpleNamespace(database=env.database, workspaces=self.manager)
        state = DashboardState(runtime=runtime, shutdown_token=TOKEN)
        self.app = Starlette(routes=register_dashboard_routes(state))

    async def post(self, payload: object, *, token: str | None = TOKEN, client_host: str = "127.0.0.1"):
        headers = () if token is None else (("Authorization", f"Bearer {token}"), ("Content-Type", "application/json"))
        return await api_request(self.app, ROUTE, body=json.dumps(payload).encode("utf-8"), headers=headers, client_host=client_host)


async def test_the_route_returns_the_entries_of_a_dry_run_and_removes_on_request(env: Env) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    daemon = Daemon(env)
    status, body, _ = await daemon.post({"older_than_days": 7, "remove": False})
    assert status == 200, body
    [entry] = body["workspaces"]
    assert (entry["outcome"], entry["phase"], entry["board"], entry["root"]) == ("would_remove", 1, "plan", str(root))
    assert set(entry) == {"project_root", "board", "phase", "state", "root", "board_updated_at", "outcome", "detail"}
    assert root.exists()
    status, body, _ = await daemon.post({"older_than_days": 7, "remove": True})
    assert status == 200, body
    assert [item["outcome"] for item in body["workspaces"]] == ["removed"]
    assert not root.exists()


@pytest.mark.parametrize("token", [None, "wrong-token", ""])
async def test_the_route_refuses_a_request_without_the_daemon_token_and_removes_nothing(env: Env, token: str | None) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    status, body, _ = await Daemon(env).post({"older_than_days": 0, "remove": True}, token=token)
    assert status == 401 and body["code"] == "unauthorized"
    assert root.exists()


async def test_the_route_refuses_a_client_that_is_not_loopback(env: Env) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    status, _body, _ = await Daemon(env).post({"older_than_days": 0, "remove": True}, client_host="192.0.2.7")
    assert status == 403
    assert root.exists()


@pytest.mark.parametrize(
    "payload",
    [
        {"older_than_days": -1, "remove": True}, {"older_than_days": "7", "remove": True}, {"older_than_days": True, "remove": True},
        {"older_than_days": 7, "remove": "yes"}, {"older_than_days": 7}, {"remove": True}, {"older_than_days": 7, "remove": True, "x": 1},
    ],
)
async def test_the_route_rejects_a_bad_body_and_removes_nothing(env: Env, payload: dict) -> None:
    root = _workspace(env, 1)
    _age(env, env.board_id, 30)
    status, body, _ = await Daemon(env).post(payload)
    assert status == 400 and body["code"] == "invalid_request"
    assert root.exists()
