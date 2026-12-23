"""End to end: two parallel phases of a `workspaces` board exchange work through a handoff and a pull.

Phase 2 depends on phase 1 and starts while the phase 1 job still runs. Its first job asks for the phase 1 claims,
gets `invalid_state`, and ends with `NEXT: WAITING phase:1`. Phase 1 then hands off and ends. The test acts as the
Coordinator: it restores the phase 1 handoff into the checkout and sets phase 1 done, which removes its workspace.
Phase 2 runs again in the same workspace, pulls, edits, and ends, and the Coordinator restores its claims too.
"""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
from typing import Any

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.runner.drivers import DriverResult
from tests.orchestration_helpers import FakeDrivers, repository
from tests.test_dashboard_api import api_request
from tests.test_handoffs import _call, _done, tree
from tests.test_server import _connected_client, _serve_config

SLUG = "parallel"
WAIT_S = 60
WAITING = "NEXT: WAITING phase:1"
BASE_FILES = {
    "lib/core.py": b"core v0\n",
    "lib/old.py": b"old\n",
    "app/main.py": b"main v0\n",
    "app/keep.txt": b"keep\n",
    "README.md": b"baseline\n",
}
PHASE_1_FILES = {"lib/core.py": b"core v1\n", "lib/new.py": b"new in lib\n", "stray.txt": b"outside the claims\n"}
PHASE_2_FILES = {"app/main.py": b"main v1 uses core v1\n", "app/extra.py": b"extra\n"}
EXPECTED = {
    "lib/core.py": b"core v1\n",
    "lib/new.py": b"new in lib\n",
    "app/main.py": b"main v1 uses core v1\n",
    "app/extra.py": b"extra\n",
    "app/keep.txt": b"keep\n",
    "README.md": b"baseline\n",
}


def _two_slots(*_args: object) -> str:
    return _serve_config().replace('backend = "codex"', 'backend = "codex"\nmax_concurrency = 2')


class Run:
    """What the phase workers saw: the answers of the worker routes, in order."""

    def __init__(self) -> None:
        self.phase_1_started = asyncio.Event()
        self.release_phase_1 = asyncio.Event()
        self.calls: dict[str, list[tuple[int, dict[str, Any]]]] = {}
        self.pull_text: dict[str, str] = {}


class ParallelDrivers(FakeDrivers):
    """Fake worker CLIs that call the worker routes with the token of their job; the prompt names the role."""

    def __init__(self, app: Starlette, run: Run, workspace_roots: dict[str, Path]) -> None:
        super().__init__()
        self.app = app
        self.run = run
        self.workspace_roots = workspace_roots

    async def _route(self, name: str, route: str, env: dict[str, str], **fields: object) -> tuple[int, dict[str, Any]]:
        payload = json.dumps({"token": env["REFRACT_ASK_TOKEN"], **fields}).encode("utf-8")
        status, body, _ = await api_request(self.app, route, body=payload)
        self.run.calls.setdefault(name, []).append((status, body))
        return status, body

    async def execute(self, *, prompt: str, cwd: Path, env: dict[str, str], **kwargs: Any) -> DriverResult:
        self.workspace_roots[prompt] = cwd
        text = await getattr(self, "_" + prompt.replace("-", "_"))(cwd, env)
        return DriverResult("SUCCESS", kwargs.get("session_id") or "session", text, "", "")

    async def _phase_1(self, cwd: Path, env: dict[str, str]) -> str:
        self.run.phase_1_started.set()
        await asyncio.wait_for(self.run.release_phase_1.wait(), WAIT_S)
        tree(cwd, PHASE_1_FILES)
        (cwd / "lib" / "old.py").unlink()
        status, _body = await self._route("phase-1 handoff", "/board/handoff", env)
        assert status == 200
        return "phase 1 handed off"

    async def _phase_2_first(self, cwd: Path, env: dict[str, str]) -> str:
        tree(cwd, {"app/draft.txt": b"started before phase 1 ended\n"})
        status, body = await self._route("phase-2 pull", "/board/pull", env, phase=1)
        assert status == 409
        return f"Cannot pull yet: {body['error']}\n\n{WAITING}"

    async def _phase_2_second(self, cwd: Path, env: dict[str, str]) -> str:
        assert (cwd / "app" / "draft.txt").is_file(), "the second job did not resume in the first workspace"
        status, body = await self._route("phase-2 pull again", "/board/pull", env, phase=1)
        assert status == 200
        assert (cwd / "lib" / "core.py").read_bytes() == b"core v1\n"
        (cwd / "app" / "draft.txt").unlink()
        tree(cwd, PHASE_2_FILES)
        return f"phase 2 integrated {body['written_total']} files"


def _snapshot(root: Path) -> dict[str, bytes]:
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file() and ".git" not in path.relative_to(root).parts
    }


async def _prepare(client: Any, tmp_path: Path) -> tuple[Path, dict[str, str]]:
    project = tree(repository(tmp_path), BASE_FILES)
    base = {"path": str(project), "slug": SLUG}
    phases = [
        {"number": 1, "title": "Library", "files": ["lib"], "depends_on": []},
        {"number": 2, "title": "Application", "files": ["app"], "depends_on": [1]},
    ]
    await _call(client, "board_write", {**base, "op": "create", "data": {"phases": phases}})
    await _call(client, "board_write", {
        **base, "op": "claims", "expected_revision": 1, "data": {"claims": {"1": ["lib"], "2": ["app"]}},
    })
    checkpoint = await _call(client, "checkpoint", {**base, "op": "capture", "label": "base"})
    for number in (1, 2):
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": revision,
            "data": {"number": number, "base_checkpoint": checkpoint["checkpoint"]["id"]},
        })
    revision = (await _call(client, "board_read", base))["board"]["revision"]
    await _call(client, "board_write", {
        **base, "op": "state", "expected_revision": revision, "data": {"state": {"parallel": "workspaces"}},
    })
    return project, base


async def _submit(client: Any, project: Path, prompt: str, phase: int) -> str:
    submitted = await _call(client, "submit", {
        "path": str(project), "agent": "worker", "prompt": prompt, "session": SLUG, "phase": phase,
    })
    assert "error" not in submitted, submitted
    return submitted["job"]["id"]


async def _finish(client: Any, runtime: Any, job_id: str) -> str:
    """Wait for the job, require success, and return its result text."""
    await _call(client, "wait", {"job_ids": [job_id], "timeout_s": WAIT_S})
    job = runtime.database.job(job_id)
    assert job.state == "succeeded", job
    return job.result.text


def _handoffs(runtime: Any, base: dict[str, str], phase: int) -> list[Any]:
    board = runtime.database.board(runtime.resolve_project(base["path"]).id, base["slug"])
    return [
        item for item in runtime.database.checkpoints(board.id) if item.phase == phase and item.label == "handoff"
    ]


async def _integrate(client: Any, runtime: Any, base: dict[str, str], phase: int, claims: list[str]) -> list[str]:
    """Act as the Coordinator: restore the latest handoff claims of a phase into the checkout."""
    handoff = _handoffs(runtime, base, phase)[-1]
    current = await _call(client, "checkpoint", {**base, "op": "capture", "label": f"before phase {phase}"})
    restored = await _call(client, "checkpoint", {
        **base, "op": "restore", "phase": phase, "target": handoff.id, "expected": current["checkpoint"]["id"],
        "paths": claims,
    })
    assert "error" not in restored, restored
    return restored["written"]


@pytest.mark.asyncio
async def test_two_parallel_phases_hand_off_pull_and_integrate_in_dependency_order(tmp_path, monkeypatch):
    monkeypatch.setattr("tests.test_server._serve_config", _two_slots)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        project, base = await _prepare(client, tmp_path)
        run = Run()
        roots: dict[str, Path] = {}
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        runtime.drivers = ParallelDrivers(app, run, roots)

        # Phase 1 is still running when phase 2 starts, pulls too early, and ends with WAITING.
        first = await _submit(client, project, "phase-1", 1)
        await asyncio.wait_for(run.phase_1_started.wait(), WAIT_S)
        second = await _submit(client, project, "phase-2-first", 2)
        waiting = await _finish(client, runtime, second)
        assert runtime.database.job(first).state == "running"
        [(status, refusal)] = run.calls["phase-2 pull"]
        assert (status, refusal["code"]) == (409, "invalid_state")
        assert "end with NEXT: WAITING phase:1" in refusal["error"]
        assert waiting.rstrip().endswith(WAITING)
        assert _handoffs(runtime, base, 1) == []
        assert roots["phase-1"] != roots["phase-2-first"]
        assert _snapshot(project) == BASE_FILES

        # Phase 1 hands off and ends; its own handoff and the server handoff of the succeeded job are both claim-only.
        run.release_phase_1.set()
        await _finish(client, runtime, first)
        assert [status for status, _body in run.calls["phase-1 handoff"]] == [200]
        assert len(_handoffs(runtime, base, 1)) == 2
        board_id = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id
        posts = [post for post in runtime.database.posts(board_id, kind="handoff") if post.phase == 1]
        assert [sorted(post.mentions) for post in posts] == [["phase:2", "role:coordinator"]] * 2

        # The Coordinator integrates phase 1 and accepts it, which removes its workspace.
        written = await _integrate(client, runtime, base, 1, ["lib"])
        assert sorted(written) == ["lib/core.py", "lib/new.py", "lib/old.py"]
        assert _snapshot(project) == {
            **{name: data for name, data in BASE_FILES.items() if name != "lib/old.py"},
            "lib/core.py": b"core v1\n", "lib/new.py": b"new in lib\n",
        }
        assert "error" not in await _done(client, base, 1)
        assert not roots["phase-1"].exists()
        assert runtime.database.workspace(board_id, 1).state == "removed"
        assert roots["phase-2-first"].is_dir()

        # Phase 2 runs again in its first workspace, pulls the phase 1 claims, edits, and ends.
        third = await _submit(client, project, "phase-2-second", 2)
        await _finish(client, runtime, third)
        assert roots["phase-2-second"] == roots["phase-2-first"]
        assert [status for status, _body in run.calls["phase-2 pull again"]] == [200]
        assert (await _call(client, "board_read", base))["stale_pulls"] == []
        await _integrate(client, runtime, base, 2, ["app"])

        assert _snapshot(project) == EXPECTED
        assert not (project / "stray.txt").exists()
        assert not (project / "app" / "draft.txt").exists()
