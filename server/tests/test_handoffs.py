"""Worker handoff, pull, and diff routes: POST /board/handoff, /board/pull, and /board/diff."""

from __future__ import annotations

import json
import shutil
from pathlib import Path
from types import SimpleNamespace

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.checkpoints import CheckpointPolicy, capture, load_manifest
from refract.scheduling.asks import AskRegistry
from refract.scheduling.hub import Hub
from refract.store.database import Database
from tests.orchestration_helpers import FakeDrivers, repository
from tests.orchestration_helpers import config as make_config
from tests.test_dashboard_api import api_request
from tests.test_server import _connected_client

POLICY = CheckpointPolicy(max_bytes=10_000_000, max_file_bytes=1_000_000, exclude=())
PHASES = [
    {"number": 1, "title": "Code", "files": ["src"], "depends_on": []},
    {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": [1]},
    {"number": 3, "title": "Misc", "files": ["misc"], "depends_on": []},
    {"number": 4, "title": "Both", "files": ["both"], "depends_on": [1, 2]},
]
CLAIMS = {1: ["src"], 2: ["docs"], 3: ["misc"], 4: ["both"]}
BASE_FILES = {"src/a.py": b"one\n", "src/gone.py": b"gone\n", "docs/guide.md": b"guide\n", "misc/m.txt": b"misc\n"}


def tree(root: Path, files: dict[str, bytes]) -> Path:
    for relative, data in files.items():
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    return root


class Env:
    """A workspaces board with four phases, a base checkpoint, a ready workspace for phases 1 to 3, and one job each."""

    def __init__(self, tmp_path: Path, base_files: dict[str, bytes] = BASE_FILES) -> None:
        self.db = Database(tmp_path / "refract.db")
        (tmp_path / "project").mkdir()
        self.db.upsert_project(project_id="proj", root=(tmp_path / "project").as_posix())
        board = self.db.create_board("proj", "plan", PHASES)
        board = self.db.write_board_state(board.id, board.revision, state={"parallel": "workspaces"})
        self.db.set_claims(board.id, board.revision, CLAIMS, casefold=False)
        self.board_id = board.id
        self.store = self.db.results_dir.parent / "checkpoints" / "proj"
        base = capture(tree(tmp_path / "base", base_files), self.store, POLICY, base_paths=base_files)
        row = self.db.add_checkpoint(self.board_id, phase=None, label="base", manifest_sha=base.manifest_sha, files=base.files, bytes_=base.bytes)
        self.base = row.id
        self.roots: dict[int, Path] = {}
        for phase in (1, 2, 3):
            current = self.db.board("proj", "plan")
            self.db.update_phase(current.id, current.revision, phase, {"base_checkpoint": self.base})
            root = tree(tmp_path / "ws" / f"p{phase}", base_files)
            self.roots[phase] = root
            workspace = self.db.create_workspace(self.board_id, phase, str(root), self.base)
            self.db.set_workspace_state(workspace.id, "ready")
        hub = Hub()
        registry = AskRegistry(self.db, hub)
        self.hub = hub
        self.tokens: dict[str, str] = {}
        for job_id, board_id, phase in (
            ("job-1", self.board_id, 1), ("job-2", self.board_id, 2), ("job-3", self.board_id, 3),
            ("job-out", self.board_id, 3), ("job-free", None, None),
        ):
            self.db.create_job(
                job_id=job_id, project_id="proj", agent="worker", profile="p", prompt="work", plan_json="{}",
                session="plan", fresh=True, board_id=board_id, phase=phase,
            )
            self.tokens[job_id] = registry.issue_token(job_id)
        for job_id, phase in (("job-1", 1), ("job-2", 2), ("job-3", 3)):
            self.db.set_job_workspace_root(job_id, str(self.roots[phase]))
        config = make_config(tmp_path / "home")
        runtime = SimpleNamespace(
            database=self.db, hub=hub, ask_registry=registry, catalogs=SimpleNamespace(for_root=lambda _root: config),
        )
        self.app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    async def call(self, route: str, job: str, **fields: object) -> tuple[int, dict]:
        payload = {"token": self.tokens[job], **fields}
        status, body, _ = await api_request(self.app, route, body=json.dumps(payload).encode("utf-8"))
        return status, body

    def handoffs(self, phase: int) -> list:
        return [item for item in self.db.checkpoints(self.board_id) if item.phase == phase and item.label == "handoff"]

    def pulls(self) -> list[tuple[int, int, str]]:
        rows = self.db._connection.execute(
            "SELECT consumer_phase, producer_phase, checkpoint_id FROM pulls ORDER BY consumer_phase, producer_phase"
        ).fetchall()
        return [(row[0], row[1], row[2]) for row in rows]


@pytest.fixture
def env(tmp_path: Path):
    value = Env(tmp_path)
    yield value
    value.db.close()


def _change_producer(env: Env) -> None:
    root = env.roots[1]
    (root / "src" / "a.py").write_bytes(b"two\n")
    (root / "src" / "gone.py").unlink()
    (root / "src" / "new.py").write_bytes(b"new\n")
    (root / "docs" / "guide.md").write_bytes(b"edited outside the claims\n")
    (root / "extra.txt").write_bytes(b"also outside\n")


# Task 1: handoff


@pytest.mark.asyncio
async def test_handoff_holds_only_the_claimed_paths_and_lists_the_other_changes(env: Env) -> None:
    _change_producer(env)
    status, body = await env.call("/board/handoff", "job-1")
    assert status == 200, body
    [row] = env.handoffs(1)
    assert (row.source, row.phase, row.label) == ("workspace", 1, "handoff")
    assert body["checkpoint"] == row.id
    assert sorted(load_manifest(env.store, row.manifest_sha)) == ["src/a.py", "src/new.py"]
    assert (row.files, row.bytes) == (2, len(b"two\n") + len(b"new\n"))
    assert body["outside_claims"] == ["docs/guide.md", "extra.txt"]
    assert body["outside_claims_total"] == 2


@pytest.mark.asyncio
async def test_handoff_writes_a_post_that_mentions_each_dependent_phase_and_the_coordinator(env: Env) -> None:
    _change_producer(env)
    with env.hub.subscribe() as subscription:
        status, body = await env.call("/board/handoff", "job-1")
        assert status == 200
        assert await subscription.wait(1.0)
        assert ("", "board") in subscription.drain()
    [post] = env.db.posts(env.board_id, kind="handoff")
    assert body["post"] == post.id
    assert (post.phase, post.author_kind, post.author_job_id) == (1, "job", "job-1")
    assert sorted(post.mentions) == ["phase:2", "phase:4", "role:coordinator"]
    assert body["mentions"] == list(post.mentions)
    assert env.handoffs(1)[0].id in post.body
    assert "docs/guide.md" in post.body


@pytest.mark.asyncio
async def test_handoff_takes_the_board_and_phase_from_the_token_only(env: Env) -> None:
    status, _body = await env.call("/board/handoff", "job-3", phase=1, board="other", slug="other")
    assert status == 200
    assert [len(env.handoffs(phase)) for phase in (1, 2, 3)] == [0, 0, 1]


@pytest.mark.asyncio
async def test_a_second_handoff_adds_a_newer_checkpoint(env: Env) -> None:
    await env.call("/board/handoff", "job-1")
    (env.roots[1] / "src" / "a.py").write_bytes(b"two\n")
    status, _body = await env.call("/board/handoff", "job-1")
    assert status == 200
    first, second = env.handoffs(1)
    assert first.manifest_sha != second.manifest_sha
    assert len(env.db.posts(env.board_id, kind="handoff")) == 2


@pytest.mark.asyncio
@pytest.mark.parametrize("route", ["/board/handoff", "/board/pull", "/board/diff"])
async def test_a_job_outside_a_workspace_gets_invalid_request(env: Env, route: str) -> None:
    fields = {"phase": 1} if route == "/board/pull" else {}
    status, body = await env.call(route, "job-out", **fields)
    assert (status, body["code"]) == (400, "invalid_request")
    assert "workspace" in body["error"]
    assert env.handoffs(3) == [] and env.pulls() == []


@pytest.mark.asyncio
async def test_a_handoff_of_a_workspace_that_is_not_ready_gets_invalid_state(env: Env) -> None:
    workspace = env.db.workspace(env.board_id, 1)
    env.db.set_workspace_state(workspace.id, "failed")
    status, body = await env.call("/board/handoff", "job-1")
    assert (status, body["code"]) == (409, "invalid_state")
    assert env.handoffs(1) == []


@pytest.mark.asyncio
@pytest.mark.parametrize("route", ["/board/handoff", "/board/pull", "/board/diff"])
async def test_routes_reject_bad_tokens_unbound_jobs_and_foreign_clients(env: Env, route: str) -> None:
    status, body, _ = await api_request(env.app, route, body=json.dumps({"token": "unknown"}).encode())
    assert (status, body["code"]) == (403, "forbidden")
    status, body, _ = await api_request(env.app, route, body=b"{}")
    assert (status, body["code"]) == (400, "invalid_request")
    status, body = await env.call(route, "job-free")
    assert (status, body["code"]) == (409, "invalid_state")
    payload = json.dumps({"token": env.tokens["job-1"]}).encode()
    status, _body, _ = await api_request(env.app, route, body=payload, client_host="192.0.2.10")
    assert status == 403


# Task 1: pull


@pytest.mark.asyncio
async def test_pull_writes_the_producer_claims_into_the_workspace_and_records_the_pull(env: Env) -> None:
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    consumer = env.roots[2]
    (consumer / "docs" / "guide.md").write_bytes(b"consumer docs\n")
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert status == 200, body
    [handoff] = env.handoffs(1)
    assert body["pull"] == {"phase": 2, "from_phase": 1, "checkpoint": handoff.id}
    assert body["written"] == ["src/a.py", "src/gone.py", "src/new.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"two\n"
    assert (consumer / "src" / "new.py").read_bytes() == b"new\n"
    assert not (consumer / "src" / "gone.py").exists()
    assert (consumer / "docs" / "guide.md").read_bytes() == b"consumer docs\n"
    assert not (consumer / "extra.txt").exists()
    assert env.pulls() == [(2, 1, handoff.id)]


def _release_claims(env: Env, phase: int) -> None:
    board = env.db.board_by_id(env.board_id)
    env.db.set_claims(board.id, board.revision, {phase: []}, casefold=False)
    assert env.db.board_by_id(env.board_id).claims.get(phase, ()) == ()


@pytest.mark.asyncio
async def test_a_handoff_stores_the_claimed_paths_of_the_producer(env: Env) -> None:
    await env.call("/board/handoff", "job-1")
    [handoff] = env.handoffs(1)
    assert handoff.paths == ("src",)


@pytest.mark.asyncio
async def test_pull_after_the_producer_released_its_claims_writes_and_deletes_by_the_stored_scope(env: Env) -> None:
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    _release_claims(env, 1)
    consumer = env.roots[2]
    (consumer / "docs" / "guide.md").write_bytes(b"consumer docs\n")
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert status == 200, body
    [handoff] = env.handoffs(1)
    assert body["written"] == ["src/a.py", "src/gone.py", "src/new.py"]
    assert (consumer / "src" / "a.py").read_bytes() == b"two\n"
    assert (consumer / "src" / "new.py").read_bytes() == b"new\n"
    assert not (consumer / "src" / "gone.py").exists()
    assert (consumer / "docs" / "guide.md").read_bytes() == b"consumer docs\n"
    assert env.pulls() == [(2, 1, handoff.id)]


@pytest.mark.asyncio
async def test_pull_of_a_handoff_without_a_stored_scope_is_refused_and_records_nothing(env: Env) -> None:
    _change_producer(env)
    captured = capture(env.roots[1], env.store, POLICY, base_paths=BASE_FILES)
    env.db.add_checkpoint(
        env.board_id, phase=1, label="handoff", manifest_sha=captured.manifest_sha, files=captured.files,
        bytes_=captured.bytes, source="workspace",
    )
    consumer = env.roots[2]
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert (status, body["code"]) == (409, "invalid_state"), body
    assert "scope" in body["error"]
    assert "handoff" in body["recovery"]
    assert (consumer / "src" / "a.py").read_bytes() == b"one\n"
    assert env.pulls() == []


@pytest.mark.asyncio
async def test_pull_of_a_handoff_with_an_empty_scope_writes_nothing_and_records_no_pull(env: Env) -> None:
    board = env.db.board_by_id(env.board_id)
    env.db.set_claims(board.id, board.revision, {1: []}, casefold=False)
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    [handoff] = env.handoffs(1)
    assert handoff.paths == ()
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert status == 200, body
    assert body["written"] == []
    assert (env.roots[2] / "src" / "a.py").read_bytes() == b"one\n"
    assert env.pulls() == []


@pytest.mark.asyncio
async def test_pull_deletes_a_base_file_that_the_producer_removed_under_a_default_excluded_directory(tmp_path: Path) -> None:
    files = {**BASE_FILES, "build/keep.py": b"keep\n", "build/old.py": b"old\n"}
    env = Env(tmp_path, files)
    try:
        board = env.db.board_by_id(env.board_id)
        env.db.set_claims(board.id, board.revision, {**CLAIMS, 1: ["src", "build"]}, casefold=False)
        (env.roots[1] / "build" / "old.py").unlink()
        (env.roots[1] / "build" / "keep.py").write_bytes(b"new keep\n")
        status, body = await env.call("/board/handoff", "job-1")
        assert status == 200, body
        consumer = env.roots[2]
        (consumer / "node_modules" / "pkg").mkdir(parents=True)
        (consumer / "node_modules" / "pkg" / "index.js").write_bytes(b"local")
        status, body = await env.call("/board/pull", "job-2", phase=1)
        assert status == 200, body
        assert body["written"] == ["build/keep.py", "build/old.py"]
        assert not (consumer / "build" / "old.py").exists()
        assert (consumer / "build" / "keep.py").read_bytes() == b"new keep\n"
        assert (consumer / "node_modules" / "pkg" / "index.js").read_bytes() == b"local"
    finally:
        env.db.close()


@pytest.mark.asyncio
async def test_pull_before_any_handoff_gets_invalid_state_with_the_waiting_text(env: Env) -> None:
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert (status, body["code"]) == (409, "invalid_state")
    assert "end with NEXT: WAITING phase:1" in body["error"]
    assert env.pulls() == []
    assert not (env.roots[2] / "src" / "new.py").exists()


@pytest.mark.asyncio
@pytest.mark.parametrize(("job", "producer"), [("job-2", 3), ("job-1", 2), ("job-3", 1), ("job-1", 1), ("job-1", 9)])
async def test_pull_of_a_phase_that_is_not_a_dependency_gets_invalid_request(env: Env, job: str, producer: int) -> None:
    await env.call("/board/handoff", "job-3")
    status, body = await env.call("/board/pull", job, phase=producer)
    assert (status, body["code"]) == (400, "invalid_request")
    assert env.pulls() == []


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", [None, 0, -1, "1", True, 1.5, []])
async def test_pull_needs_a_phase_number(env: Env, phase: object) -> None:
    fields = {} if phase is None else {"phase": phase}
    status, body = await env.call("/board/pull", "job-2", **fields)
    assert (status, body["code"]) == (400, "invalid_request")


@pytest.mark.asyncio
async def test_a_newer_handoff_after_a_pull_is_pulled_again(env: Env) -> None:
    await env.call("/board/handoff", "job-1")
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert (status, body["written"]) == (200, [])
    (env.roots[1] / "src" / "a.py").write_bytes(b"two\n")
    await env.call("/board/handoff", "job-1")
    status, body = await env.call("/board/pull", "job-2", phase=1)
    assert (status, body["written"]) == (200, ["src/a.py"])
    assert env.pulls() == [(2, 1, env.handoffs(1)[-1].id)]


# Task 1: diff


@pytest.mark.asyncio
async def test_diff_without_a_phase_writes_the_patch_from_the_base_to_the_workspace(env: Env) -> None:
    _change_producer(env)
    status, body = await env.call("/board/diff", "job-1")
    assert status == 200, body
    patch = Path(body["patch_path"]).read_text(encoding="utf-8")
    assert "-one" in patch and "+two" in patch and "+new" in patch
    assert sorted((item["path"], item["status"]) for item in body["changed"]) == [
        ("docs/guide.md", "modified"), ("extra.txt", "added"), ("src/a.py", "modified"),
        ("src/gone.py", "deleted"), ("src/new.py", "added"),
    ]
    assert body["changed_total"] == 5
    assert env.handoffs(1) == []


@pytest.mark.asyncio
async def test_diff_of_a_phase_writes_the_patch_from_its_base_to_its_latest_handoff(env: Env) -> None:
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    (env.roots[1] / "src" / "a.py").write_bytes(b"three\n")
    status, body = await env.call("/board/diff", "job-2", phase=1)
    assert status == 200, body
    patch = Path(body["patch_path"]).read_text(encoding="utf-8")
    assert "+two" in patch and "three" not in patch and "guide" not in patch
    assert [item["path"] for item in body["changed"]] == ["src/a.py", "src/gone.py", "src/new.py"]


@pytest.mark.asyncio
async def test_diff_of_a_phase_after_the_producer_released_its_claims_uses_the_stored_scope(env: Env) -> None:
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    _release_claims(env, 1)
    status, body = await env.call("/board/diff", "job-2", phase=1)
    assert status == 200, body
    assert [item["path"] for item in body["changed"]] == ["src/a.py", "src/gone.py", "src/new.py"]


@pytest.mark.asyncio
async def test_diff_of_a_handoff_without_a_stored_scope_is_refused(env: Env) -> None:
    captured = capture(env.roots[1], env.store, POLICY, base_paths=BASE_FILES)
    env.db.add_checkpoint(
        env.board_id, phase=1, label="handoff", manifest_sha=captured.manifest_sha, files=captured.files,
        bytes_=captured.bytes, source="workspace",
    )
    status, body = await env.call("/board/diff", "job-2", phase=1)
    assert (status, body["code"]) == (409, "invalid_state"), body
    assert "scope" in body["error"]


@pytest.mark.asyncio
async def test_diff_of_a_phase_selects_a_claim_in_another_case_when_claims_fold_case(env: Env, monkeypatch) -> None:
    monkeypatch.setattr("refract.board_handoffs.CASEFOLD_CLAIMS", True)
    _change_producer(env)
    await env.call("/board/handoff", "job-1")
    # Same spelling rule as the stored claim: the scope SRC reaches src/a.py.
    [handoff] = env.handoffs(1)
    env.db._connection.execute("UPDATE checkpoints SET paths='[\"SRC\"]' WHERE id=?", (handoff.id,))
    env.db._connection.commit()
    status, body = await env.call("/board/diff", "job-2", phase=1)
    assert status == 200, body
    assert [item["path"] for item in body["changed"]] == ["src/a.py", "src/gone.py", "src/new.py"]


@pytest.mark.asyncio
async def test_diff_of_a_phase_works_for_a_job_outside_a_workspace(env: Env) -> None:
    await env.call("/board/handoff", "job-1")
    status, body = await env.call("/board/diff", "job-out", phase=1)
    assert status == 200, body
    assert Path(body["patch_path"]).is_file()


@pytest.mark.asyncio
async def test_diff_of_a_phase_without_a_handoff_or_a_phase_that_is_missing_is_refused(env: Env) -> None:
    status, body = await env.call("/board/diff", "job-2", phase=1)
    assert (status, body["code"]) == (409, "invalid_state"), body
    status, body = await env.call("/board/diff", "job-2", phase=9)
    assert (status, body["code"]) == (400, "invalid_request")
    status, body = await env.call("/board/diff", "job-2", phase="1")
    assert (status, body["code"]) == (400, "invalid_request")


@pytest.mark.asyncio
async def test_responses_never_hold_the_token(env: Env) -> None:
    await env.call("/board/handoff", "job-1")
    for route, job, fields in (("/board/handoff", "job-1", {}), ("/board/pull", "job-2", {"phase": 1}), ("/board/diff", "job-1", {})):
        _status, body = await env.call(route, job, **fields)
        assert env.tokens[job] not in json.dumps(body)


# Task 2: final handoff, board_read, workspace removal, and the handoff post kind

SLUG = "plan"
PROJECT_FILES = {"src/a.py": b"base\n", "docs/d.md": b"doc\n", "README.md": b"readme\n"}


class WritingDrivers(FakeDrivers):
    """A worker that writes one claimed and one unclaimed file into its working directory."""

    def __init__(self, outcome: str = "SUCCESS") -> None:
        super().__init__({"primary": outcome})

    async def execute(self, **kwargs):
        cwd = Path(kwargs["cwd"])
        (cwd / "src").mkdir(exist_ok=True)
        (cwd / "src" / "a.py").write_bytes(b"worker\n")
        (cwd / "stray.txt").write_bytes(b"stray\n")
        return await super().execute(**kwargs)


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    payload = json.loads(response.content[0].text)
    return {"error": payload} if response.is_error else payload


async def _plan(client, tmp_path: Path, *, parallel: bool = True) -> tuple[Path, dict]:
    project = tree(repository(tmp_path), PROJECT_FILES)
    base = {"path": str(project), "slug": SLUG}
    phases = [
        {"number": 1, "title": "Code", "files": ["src"], "depends_on": []},
        {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": [1]},
    ]
    await _call(client, "board_write", {**base, "op": "create", "data": {"phases": phases}})
    await _call(client, "board_write", {**base, "op": "claims", "expected_revision": 1, "data": {"claims": {"1": ["src"], "2": ["docs"]}}})
    checkpoint = await _call(client, "checkpoint", {**base, "op": "capture", "label": "base"})
    for number in (1, 2):
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": revision, "data": {"number": number, "base_checkpoint": checkpoint["checkpoint"]["id"]},
        })
    if parallel:
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        await _call(client, "board_write", {**base, "op": "state", "expected_revision": revision, "data": {"state": {"parallel": "workspaces"}}})
    return project, base


async def _run(client, project: Path, agent: str, phase: int) -> dict:
    job = (await _call(client, "submit", {"path": str(project), "agent": agent, "prompt": "work", "session": SLUG, "phase": phase}))["job"]["id"]
    waited = await _call(client, "wait", {"job_ids": [job], "timeout_s": 60})
    return {"id": job, "wait": waited}


def _rows(runtime, base: dict, phase: int) -> list:
    board = runtime.database.board(runtime.resolve_project(base["path"]).id, base["slug"])
    return [item for item in runtime.database.checkpoints(board.id) if item.phase == phase and item.label == "handoff"]


@pytest.mark.asyncio
async def test_a_succeeded_worker_job_of_a_workspaces_board_writes_one_handoff(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        project, base = await _plan(client, tmp_path)
        runtime.drivers = WritingDrivers()
        job = await _run(client, project, "worker", 1)
        assert runtime.database.job(job["id"]).state == "succeeded"
        [row] = _rows(runtime, base, 1)
        store = runtime.database.results_dir.parent / "checkpoints" / runtime.resolve_project(base["path"]).id
        assert row.source == "workspace"
        assert sorted(load_manifest(store, row.manifest_sha)) == ["src/a.py"]
        board_id = row.board_id
        [post] = runtime.database.posts(board_id, kind="handoff")
        assert (post.phase, post.author_job_id, sorted(post.mentions)) == (1, job["id"], ["phase:2", "role:coordinator"])
        assert "stray.txt" in post.body
        assert (project / "stray.txt").exists() is False and (project / "src" / "a.py").read_bytes() == b"base\n"


@pytest.mark.asyncio
async def test_a_failing_final_handoff_posts_a_note_and_leaves_the_job_succeeded(tmp_path, monkeypatch):
    from refract.runner import jobs

    def broken(_root, _config):
        raise ValueError("bad project config")

    monkeypatch.setattr(jobs, "load_project_config", broken)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        project, base = await _plan(client, tmp_path)
        runtime.drivers = WritingDrivers()
        job = await _run(client, project, "worker", 1)
        assert runtime.database.job(job["id"]).state == "succeeded"
        assert _rows(runtime, base, 1) == []
        board_id = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id
        [note] = runtime.database.posts(board_id, kind="note")
        assert (note.author_job_id, list(note.mentions)) == (job["id"], ["role:coordinator"])
        assert "bad project config" in note.body


@pytest.mark.asyncio
@pytest.mark.parametrize(("agent", "outcome", "parallel"), [
    ("review", "SUCCESS", True), ("worker", "REQUEST_FATAL", True), ("worker", "SUCCESS", False),
])
async def test_no_final_handoff_for_a_reviewer_a_failed_job_or_a_wave_board(tmp_path, monkeypatch, agent, outcome, parallel):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        project, base = await _plan(client, tmp_path, parallel=parallel)
        runtime.drivers = WritingDrivers(outcome)
        job = await _run(client, project, agent, 1)
        assert runtime.database.job(job["id"]).state == ("succeeded" if outcome == "SUCCESS" else "failed")
        assert _rows(runtime, base, 1) == []
        assert runtime.database.posts(runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id, kind="handoff") == []


async def _workspace(runtime, base: dict, phase: int, files: dict[str, bytes], state: str = "ready") -> Path:
    board = runtime.database.board(runtime.resolve_project(base["path"]).id, base["slug"])
    root = tree(runtime.database.results_dir.parent / "ws" / f"{base['slug']}-p{phase}", files)
    created = runtime.database.create_workspace(board.id, phase, str(root), "base-checkpoint")
    runtime.database.set_workspace_state(created.id, state)
    return root


@pytest.mark.asyncio
async def test_board_read_reports_the_workspace_of_each_phase_and_the_stale_pulls(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        roots = {phase: await _workspace(runtime, base, phase, PROJECT_FILES) for phase in (1, 2)}
        board = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG)
        first = runtime.database.add_checkpoint(board.id, phase=1, label="handoff", manifest_sha="1" * 64, files=1, bytes_=1, source="workspace")
        runtime.database.add_pull(board.id, 2, 1, first.id)
        read = await _call(client, "board_read", base)
        assert [(item["phase"], item["state"], item["root"]) for item in read["workspaces"]] == [
            (1, "ready", str(roots[1])), (2, "ready", str(roots[2])),
        ]
        assert read["stale_pulls"] == []
        second = runtime.database.add_checkpoint(board.id, phase=1, label="handoff", manifest_sha="2" * 64, files=1, bytes_=1, source="workspace")
        read = await _call(client, "board_read", base)
        assert read["stale_pulls"] == [
            {"consumer_phase": 2, "producer_phase": 1, "pulled_checkpoint": first.id, "latest_handoff": second.id},
        ]
        limited = await _call(client, "board_read", {**base, "phase": 1})
        assert [item["phase"] for item in limited["workspaces"]] == [1]
        assert limited["stale_pulls"] == []
        consumer = await _call(client, "board_read", {**base, "phase": 2})
        assert [item["phase"] for item in consumer["workspaces"]] == [2]
        assert len(consumer["stale_pulls"]) == 1


async def _done(client, base: dict, number: int) -> dict:
    revision = (await _call(client, "board_read", base))["board"]["revision"]
    return await _call(client, "board_write", {
        **base, "op": "phase", "expected_revision": revision, "data": {"number": number, "status": "done", "summary": "accepted"},
    })


@pytest.mark.asyncio
async def test_setting_a_phase_done_removes_its_workspace_and_leaves_the_others(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        roots = {phase: await _workspace(runtime, base, phase, PROJECT_FILES) for phase in (1, 2)}
        board_id = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id
        assert "error" not in await _done(client, base, 1)
        assert not roots[1].exists() and roots[2].is_dir()
        assert [runtime.database.workspace(board_id, phase).state for phase in (1, 2)] == ["removed", "ready"]


@pytest.mark.asyncio
async def test_a_blocked_removal_leaves_removing_and_the_next_board_write_retries_it(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        root = await _workspace(runtime, base, 1, PROJECT_FILES)
        board_id = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id
        runtime.workspaces.remove_delay_s = 0.0
        real = shutil.rmtree

        def locked(*_args, **_kwargs):
            raise PermissionError(13, "locked")

        monkeypatch.setattr(shutil, "rmtree", locked)
        assert "error" not in await _done(client, base, 1)
        assert runtime.database.workspace(board_id, 1).state == "removing" and root.is_dir()
        monkeypatch.setattr(shutil, "rmtree", real)
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        await _call(client, "board_write", {**base, "op": "phase", "expected_revision": revision, "data": {"number": 2, "summary": "next write"}})
        assert runtime.database.workspace(board_id, 1).state == "removed" and not root.exists()


@pytest.mark.asyncio
async def test_setting_the_board_done_removes_every_remaining_workspace_and_leaves_other_boards_alone(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        other = {**base, "slug": "other-plan"}
        await _call(client, "board_write", {
            **other, "op": "create", "data": {"phases": [{"number": 1, "title": "Other", "files": ["src"], "depends_on": []}]},
        })
        ready = await _workspace(runtime, base, 1, PROJECT_FILES)
        failed = await _workspace(runtime, base, 2, PROJECT_FILES, state="failed")
        kept = await _workspace(runtime, other, 1, PROJECT_FILES)
        project_id = runtime.resolve_project(base["path"]).id
        board_id = runtime.database.board(project_id, SLUG).id
        other_id = runtime.database.board(project_id, "other-plan").id
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        written = await _call(client, "board_write", {**base, "op": "state", "expected_revision": revision, "data": {"status": "DONE"}})
        assert "error" not in written
        assert not ready.exists() and not failed.exists() and kept.is_dir()
        assert [runtime.database.workspace(board_id, phase).state for phase in (1, 2)] == ["removed", "removed"]
        assert runtime.database.workspace(other_id, 1).state == "ready"


@pytest.mark.asyncio
async def test_a_phase_that_is_not_done_keeps_its_workspace(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        root = await _workspace(runtime, base, 1, PROJECT_FILES)
        revision = (await _call(client, "board_read", base))["board"]["revision"]
        await _call(client, "board_write", {**base, "op": "phase", "expected_revision": revision, "data": {"number": 1, "status": "in_progress"}})
        assert root.is_dir()


def test_the_refusal_of_a_handoff_post_names_the_worker_command_and_not_the_answer_tool() -> None:
    from refract.api.mcp.board import server_kind_error

    handoff = server_kind_error("handoff")
    assert handoff.code == "invalid_request" and "handoff posts" in str(handoff)
    assert "refract board handoff" in handoff.next_action
    assert "answer tool" not in handoff.next_action
    for kind in ("question", "answer"):
        assert "answer tool" in server_kind_error(kind).next_action


@pytest.mark.asyncio
async def test_board_post_still_refuses_every_server_kind(tmp_path, monkeypatch):
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        _project, base = await _plan(client, tmp_path)
        for kind in ("handoff", "question", "answer"):
            refused = await _call(client, "board_post", {**base, "kind": kind, "body": "x"})
            assert "error" in refused
        board_id = runtime.database.board(runtime.resolve_project(base["path"]).id, SLUG).id
        assert runtime.database.posts(board_id) == []
