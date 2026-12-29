"""Contract tests for host jobs: the open and close routes, the token file, the lease, and the guards."""

from __future__ import annotations

import asyncio
import http.client
import json
import os
import socket
import stat
import threading
import time
from collections.abc import Iterator
from contextlib import asynccontextmanager, suppress
from pathlib import Path
from types import SimpleNamespace

import pytest

from tests.api.support import bb_host_open_body, bb_host_post
from tests.contract.conftest import ContractDaemon, wait_for_job

NO_ANSWER_TEXT = "No answer from coordinator; use your best judgment or end with BLOCKED."
STOP_ACTION = "Stop the agent of this job in the host; the daemon cannot stop it."
PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]
# The lease of the lease tests. A worker call at LEASE_CALL_S moves the deadline past LEASE_CHECK_S.
LEASE_S = 6
LEASE_CALL_S = 3.5
LEASE_CHECK_S = 8.0


class Events:
    """The `data:` frames of the dashboard event stream, read on a thread."""

    def __init__(self, port: int) -> None:
        self.frames: list[tuple[str, str]] = []
        self._conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        self._conn.request("GET", "/dashboard/api/events")
        self._socket = self._conn.sock
        self._response = self._conn.getresponse()
        assert self._response.status == 200
        assert self._response.readline().startswith(b": connected")
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        try:
            while line := self._response.readline():
                if line.startswith(b"data: "):
                    frame = json.loads(line[6:])
                    self.frames.append((frame["job_id"], frame["kind"]))
        except (AttributeError, OSError, ValueError, http.client.HTTPException):  # close() ends the read with any of these.
            return

    async def expect(self, job_id: str, kind: str) -> None:
        await _eventually(lambda: (job_id, kind) in self.frames)

    def close(self) -> None:
        # Without the shutdown, close() waits for the read thread, which waits up to 15 s for a keepalive frame.
        with suppress(OSError):
            self._socket.shutdown(socket.SHUT_RDWR)
        self._conn.close()


@pytest.fixture
def contract(tmp_path: Path) -> Iterator[ContractDaemon]:
    """A daemon that is not started yet, with one job slot. A test that calls submit takes worker_contract instead."""
    yield from _contract(tmp_path, workers=False)


@pytest.fixture
def worker_contract(tmp_path: Path) -> Iterator[ContractDaemon]:
    """The same daemon with the fake worker CLIs."""
    yield from _contract(tmp_path, workers=True)


def _contract(tmp_path: Path, *, workers: bool) -> Iterator[ContractDaemon]:
    instance = ContractDaemon(tmp_path, workers=workers)
    _set_daemon_keys(instance, "max_jobs = 1")
    try:
        yield instance
    finally:
        instance.stop()


def _set_daemon_keys(contract: ContractDaemon, lines: str) -> None:
    text = contract.config_path.read_text(encoding="utf-8")
    old = "max_jobs = 1" if "max_jobs = 1" in text else "max_jobs = 4"
    assert old in text
    contract.config_path.write_text(text.replace(old, lines), encoding="utf-8")


@asynccontextmanager
async def _env(contract: ContractDaemon):
    """Start the daemon and create the board "wave" in its repository."""
    contract.start()
    async with contract.mcp_session() as client:
        env = SimpleNamespace(daemon=contract, client=client, root=str(contract.repo), texts=[])
        is_error, created = await _call(env, "board_write", {
            "path": env.root, "slug": "wave", "op": "create", "data": {"phases": PHASES},
        })
        assert not is_error, created
        yield env


async def _call(env, name: str, arguments: dict) -> tuple[bool, dict]:
    response = await env.client.call_tool(name, arguments)
    text = response.content[0].text
    env.texts.append(text)
    return response.is_error, json.loads(text)


async def _open(env, **overrides) -> dict:
    """Open a host job through the hook route and return the job as `wait` shows it."""
    body = bb_host_open_body(env.root, **{"prompt": "Do phase 1.", **overrides})
    response = bb_host_post(env.daemon, "/host-jobs/open", body)
    env.texts.append(response.body.decode())
    assert response.status == 200, response.body
    _is_error, waited = await _call(env, "wait", {"job_ids": [response.json()["job_id"]], "timeout_s": 0})
    return waited["job"]


def _close(env, job_id: str, state: str = "succeeded", result: str = "done", model: str = "") -> tuple[int, dict]:
    payload = {"job_id": job_id, "state": state, "result": result, "model": model}
    response = bb_host_post(env.daemon, "/host-jobs/close", payload)
    env.texts.append(response.body.decode())
    return response.status, response.json()


def _token_file(env, job_id: str) -> Path:
    return env.daemon.home / "host-tokens" / job_id


def _token(env, job_id: str) -> str:
    return _token_file(env, job_id).read_text(encoding="utf-8").strip()


async def _http(env, route: str, payload: dict, **kwargs) -> tuple[int, dict]:
    response = await env.daemon.async_http_request("POST", route, body=payload, timeout=30, **kwargs)
    return response.status, response.json()


async def _dashboard(env, route: str, payload: dict) -> tuple[int, dict]:
    origin = env.daemon.base_url
    headers = {"Origin": origin, "X-Refract-Dashboard": "1", "Sec-Fetch-Site": "same-origin"}
    return await _http(env, route, payload, headers=headers)


async def _token_status(env, token: str) -> int:
    """The status of a worker route for `token`: 200 for an active token and 403 for any other."""
    status, _body = await _http(env, "/board/prompt", {"token": token})
    return status


async def _eventually(check, timeout_s: float = 15.0) -> None:
    deadline = time.monotonic() + timeout_s
    while not check():
        assert time.monotonic() < deadline, "condition not reached"
        await asyncio.sleep(0.02)


def _record(env, job_id: str) -> dict:
    [row] = env.daemon.query_db("SELECT * FROM jobs WHERE id = ?", (job_id,))
    return row


def _attempts(env, job_id: str) -> list[dict]:
    return env.daemon.query_db("SELECT * FROM attempts WHERE job_id = ? ORDER BY seq", (job_id,))


def _job_ids(env) -> list[str]:
    return [row["id"] for row in env.daemon.query_db("SELECT id FROM jobs ORDER BY created_at")]


async def _posts(env, kind: str | None = None) -> list[dict]:
    """The posts of the board "wave" in ID order, each with its header fields and its full body."""
    base = {"path": env.root, "slug": "wave"}
    _is_error, read = await _call(env, "board_read", {**base, "limit": 200})
    headers = [post for post in read["posts"] if kind is None or post["kind"] == kind]
    bodies = {row["id"]: row["body"] for row in env.daemon.query_db("SELECT id, body FROM posts")}
    return [{**post, "body": bodies[post["id"]]} for post in headers]


def _open_questions(env, job_id: str) -> list[dict]:
    return env.daemon.query_db("SELECT * FROM questions WHERE job_id = ? AND state = 'open'", (job_id,))


async def _prompt_post(env) -> None:
    is_error, posted = await _call(env, "board_post", {
        "path": env.root, "slug": "wave", "phase": 1, "kind": "prompt", "body": "Do it",
    })
    assert not is_error, posted


async def _ask(env, job: dict, question: str = "Which file?"):
    asking = asyncio.create_task(_http(env, "/ask", {"token": _token(env, job["id"]), "question": question}))
    await _eventually(lambda: _open_questions(env, job["id"]))
    return asking, _open_questions(env, job["id"])[0]["id"]


@pytest.mark.asyncio
async def test_open_creates_running_job_attempt_plan_entry_and_private_token_file(contract):
    async with _env(contract) as env:
        job = await _open(env)
        assert (job["state"], job["agent"], job["session"], job["phase"]) == ("running", "worker", "wave", 1)
        record = _record(env, job["id"])
        [board] = env.daemon.query_db("SELECT id FROM boards")
        assert (record["owner"], record["board_id"], record["phase"], record["pgid"], record["state"]) == (
            "host", board["id"], 1, None, "running",
        )
        assert record["prompt"] == "Do phase 1."
        assert [(a["seq"], a["reason"], a["target"], a["backend"], a["model"], a["state"]) for a in _attempts(env, job["id"])] == [
            (1, "initial", "host", "claude", "sonnet", "running"),
        ]
        plan = json.loads(record["plan_json"])
        assert [(t["id"], t["backend"], t["model"]) for t in plan["targets"]] == [("host", "claude", "sonnet")]
        token_file = _token_file(env, job["id"])
        token = _token(env, job["id"])
        assert token
        await _prompt_post(env)
        assert await _token_status(env, token) == 200
        assert token not in "".join(env.texts)
        if os.name == "posix":
            assert stat.S_IMODE(token_file.stat().st_mode) == 0o600
            assert stat.S_IMODE(token_file.parent.stat().st_mode) == 0o700


@pytest.mark.asyncio
async def test_open_rejects_unknown_board_and_phase_without_writing_a_job(contract):
    async with _env(contract) as env:
        for overrides in ({"plan": "nope"}, {"phase": 9}, {"role": "scout"}, {"prompt": " "}):
            body = bb_host_open_body(env.root, **overrides)
            response = bb_host_post(env.daemon, "/host-jobs/open", body)
            assert (response.status, response.json()["code"]) == (400, "invalid_request"), overrides
        assert _job_ids(env) == []
        tokens = env.daemon.home / "host-tokens"
        assert not tokens.exists() or not list(tokens.iterdir())


@pytest.mark.asyncio
async def test_close_succeeded_stores_result_revokes_token_and_removes_file(contract):
    async with _env(contract) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        await _prompt_post(env)
        assert _close(env, job["id"], result="ERP reply") == (200, {"job_id": job["id"], "state": "succeeded"})
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert (waited["job"]["state"], waited["result"]) == ("succeeded", "ERP reply")
        assert [a["state"] for a in _attempts(env, job["id"])] == ["succeeded"]
        assert await _token_status(env, token) == 403
        assert not _token_file(env, job["id"]).exists()
        status, again = _close(env, job["id"], "failed", "late")
        assert (status, again["code"]) == (409, "invalid_state")
        assert _record(env, job["id"])["state"] == "succeeded"
        assert token not in "".join(env.texts)


@pytest.mark.asyncio
async def test_close_failed_keeps_the_reply_and_stores_an_error(contract):
    async with _env(contract) as env:
        job = await _open(env)
        status, _body = _close(env, job["id"], "failed", "stopped")
        assert status == 200
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert (waited["job"]["state"], waited["result"]) == ("failed", "stopped")
        assert _record(env, job["id"])["error"] == "stopped"
        assert [a["state"] for a in _attempts(env, job["id"])] == ["failed"]


@pytest.mark.asyncio
async def test_close_rejects_unknown_and_external_jobs(worker_contract):
    async with _env(worker_contract) as env:
        status, payload = _close(env, "missing", "failed")
        assert (status, payload["code"]) == (404, "unknown_job")
        _is_error, submitted = await _call(env, "submit", {"path": env.root, "agent": "advise", "prompt": "x"})
        external = submitted["job"]["id"]
        await wait_for_job(env.client, external, timeout_s=15)
        status, payload = _close(env, external, "failed")
        assert (status, payload["code"]) == (400, "invalid_request")


@pytest.mark.asyncio
async def test_host_token_works_on_board_steps_and_ask_routes(contract):
    async with _env(contract) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        await _prompt_post(env)
        status, body = await _http(env, "/board/prompt", {"token": token})
        assert (status, body["post"]["body"]) == (200, "Do it")
        status, _body = await _http(env, "/board/post", {"token": token, "kind": "note", "body": "hello"})
        assert status == 200
        notes = await _posts(env, "note")
        assert [(post["author_kind"], post["author_job_id"], post["phase"]) for post in notes] == [("job", job["id"], 1)]
        steps = [{"title": "Edit", "status": "in_progress"}]
        status, _body = await _http(env, "/steps", {"token": token, "steps": steps})
        assert status == 200
        _is_error, read = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert read["steps"] == steps
        asking = asyncio.create_task(_http(env, "/ask", {"token": token, "question": "Which file?"}))
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 15})
        assert waited["pending_question"]["text"] == "Which file?"
        is_error, _answered = await _call(env, "answer", {"job_id": job["id"], "answer": "one.py"})
        assert not is_error
        assert await asking == (200, {"answer": "one.py"})
        assert token not in "".join(env.texts)


@pytest.mark.asyncio
@pytest.mark.parametrize("call", ["validate", "steps", "ask"])
async def test_each_worker_call_moves_the_lease_deadline(contract, call):
    _set_daemon_keys(contract, f"max_jobs = 1\nhost_job_lease_s = {LEASE_S}")
    async with _env(contract) as env:
        await _prompt_post(env)
        job = await _open(env)
        opened = time.monotonic()
        token = _token(env, job["id"])
        await asyncio.sleep(LEASE_CALL_S)
        asking = None
        if call == "validate":
            assert await _token_status(env, token) == 200
        elif call == "steps":
            status, _body = await _http(env, "/steps", {"token": token, "steps": [{"title": "Edit", "status": "done"}]})
            assert status == 200
        else:
            asking, _question_id = await _ask(env, job, "q?")
        await asyncio.sleep(max(0.0, opened + LEASE_CHECK_S - time.monotonic()))
        assert _record(env, job["id"])["state"] == "running"
        await _eventually(lambda: _record(env, job["id"])["state"] == "interrupted")
        if asking is not None:
            assert await asking == (200, {"answer": NO_ANSWER_TEXT})


@pytest.mark.asyncio
async def test_lease_expiry_interrupts_job_and_attempt_revokes_token_and_expires_the_question(contract):
    _set_daemon_keys(contract, f"max_jobs = 1\nhost_job_lease_s = {LEASE_S}")
    async with _env(contract) as env:
        await _prompt_post(env)
        job = await _open(env)
        token = _token(env, job["id"])
        asking, question_id = await _ask(env, job, "q?")
        assert await asyncio.wait_for(asking, 30) == (200, {"answer": NO_ANSWER_TEXT})
        await _eventually(
            lambda: _record(env, job["id"])["state"] == "interrupted" and not _token_file(env, job["id"]).exists()
        )
        assert [a["state"] for a in _attempts(env, job["id"])] == ["interrupted"]
        await _eventually(lambda: env.daemon.query_db(
            "SELECT state FROM questions WHERE id = ?", (question_id,),
        ) == [{"state": "expired"}])
        assert await _token_status(env, token) == 403
        status, payload = _close(env, job["id"], result="late")
        assert (status, payload["code"]) == (409, "invalid_state")
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert waited["job"]["state"] == "interrupted"
        assert len(await _posts(env, "question")) == 1
        assert await _posts(env, "answer") == []
        assert await _posts(env, "result") == []
        assert token not in "".join(env.texts)


@pytest.mark.asyncio
async def test_daemon_start_interrupts_host_jobs_without_a_kill_and_purges_token_files(contract):
    async with _env(contract) as env:
        job = await _open(env)
    token_file = contract.home / "host-tokens" / job["id"]
    contract.stop(kill=True)
    assert token_file.exists()
    contract.start()
    env = SimpleNamespace(daemon=contract)
    record = _record(env, job["id"])
    # A host job has no process group, so the recovery has nothing to kill.
    assert (record["state"], record["pgid"]) == ("interrupted", None)
    assert [a["state"] for a in _attempts(env, job["id"])] == ["interrupted"]
    assert list(token_file.parent.iterdir()) == []


@pytest.mark.asyncio
async def test_cancel_closes_a_host_job_in_the_tool_and_the_dashboard_and_revokes_its_token(contract):
    async with _env(contract) as env:
        await _prompt_post(env)
        for surface in ("tool", "dashboard"):
            job = await _open(env)
            token = _token(env, job["id"])
            if surface == "tool":
                is_error, payload = await _call(env, "cancel", {"job_id": job["id"]})
                assert not is_error and payload["cancel_status"] == "terminated", payload
                assert STOP_ACTION in json.dumps(payload)
            else:
                status, body = await _dashboard(env, f"/dashboard/api/jobs/{job['id']}/cancel", {})
                assert (status, body["state"], body["next_action"]) == (200, "cancelled", STOP_ACTION)
            assert _record(env, job["id"])["state"] == "cancelled"
            assert [a["state"] for a in _attempts(env, job["id"])] == ["cancelled"]
            assert await _token_status(env, token) == 403
            assert not _token_file(env, job["id"]).exists()
            status, again = _close(env, job["id"])
            assert (status, again["code"]) == (409, "invalid_state")
            is_error, payload = await _call(env, "cancel", {"job_id": job["id"]})
            assert not is_error and payload["cancel_status"] == "already_terminal"
        assert await _posts(env, "result") == []


@pytest.mark.asyncio
async def test_submit_from_job_rejects_a_host_job_in_any_state(worker_contract):
    async with _env(worker_contract) as env:
        job = await _open(env)
        for state in ("running", "succeeded"):
            if state == "succeeded":
                _close(env, job["id"])
            is_error, payload = await _call(env, "submit", {"path": env.root, "from_job": job["id"]})
            assert is_error and payload["code"] == "invalid_request", state
        assert _job_ids(env) == [job["id"]]


@pytest.mark.asyncio
async def test_host_job_uses_no_scheduler_capacity_and_blocks_no_external_job(worker_contract):
    async with _env(worker_contract) as env:
        job = await _open(env)
        _is_error, submitted = await _call(env, "submit", {"path": env.root, "agent": "worker", "prompt": "x", "session": "wave"})
        done = await wait_for_job(env.client, submitted["job"]["id"], timeout_s=15)
        assert done["job"]["state"] == "succeeded"
        assert _record(env, job["id"])["state"] == "running"
        daemon_token = json.loads((worker_contract.home / "daemon.json").read_text(encoding="utf-8"))["token"]
        report = await _http(env, "/dashboard/api/shutdown", {}, headers={"Authorization": f"Bearer {daemon_token}"})
        assert report == (200, {"stopping": False, "running": 1, "queued": 0})


@pytest.mark.asyncio
async def test_review_of_a_host_job_excludes_the_claude_target_with_the_same_model(worker_contract):
    async with _env(worker_contract) as env:
        job = await _open(env, model="fake-claude")
        _close(env, job["id"])
        is_error, submitted = await _call(env, "submit", {
            "path": env.root, "agent": "review", "prompt": "review it", "review_of": [job["id"]],
        })
        assert not is_error, submitted
        job_id = submitted["job"]["id"]
        plan = json.loads(_record(env, job_id)["plan_json"])
        assert ([t["id"] for t in plan["targets"]], plan["excluded_targets"]) == (["claude-secondary"], ["claude-primary"])
        done = await wait_for_job(env.client, job_id, timeout_s=15)
        assert done["job"]["state"] == "succeeded"
        assert [a["target"] for a in _attempts(env, job_id)] == ["claude-secondary"]


@pytest.mark.asyncio
async def test_host_question_and_mcp_answer_write_one_post_each_and_stale_question_id_is_rejected(contract):
    async with _env(contract) as env:
        job = await _open(env)
        events = Events(contract.port)
        try:
            asking, question_id = await _ask(env, job)
            [question] = await _posts(env, "question")
            assert (
                question["author_kind"], question["author_job_id"], question["phase"], question["body"], question["mentions"],
            ) == ("job", job["id"], 1, "Which file?", [])
            await events.expect("", "board")
            assert await _posts(env, "answer") == []
            is_error, stale = await _call(env, "answer", {
                "job_id": job["id"], "answer": "wrong", "question_id": str(question_id + 1),
            })
            assert is_error and stale["code"] == "invalid_state"
            assert await _posts(env, "answer") == []
            assert _open_questions(env, job["id"])
            events.frames.clear()
            is_error, _answered = await _call(env, "answer", {
                "job_id": job["id"], "answer": "one.py", "question_id": str(question_id),
            })
            assert not is_error
            assert await asking == (200, {"answer": "one.py"})
            await events.expect("", "board")
        finally:
            events.close()
        [answer] = await _posts(env, "answer")
        assert (answer["author_kind"], answer["author_job_id"], answer["phase"], answer["body"], answer["mentions"]) == (
            "coordinator", None, 1, "one.py", [f"job:{job['id']}"],
        )
        assert len(await _posts(env, "question")) == 1


@pytest.mark.asyncio
async def test_mcp_answer_without_question_id_answers_the_open_question(contract):
    async with _env(contract) as env:
        job = await _open(env)
        asking, _question_id = await _ask(env, job)
        is_error, _answered = await _call(env, "answer", {"job_id": job["id"], "answer": "one.py"})
        assert not is_error
        assert (await asking)[1] == {"answer": "one.py"}
        assert [post["author_kind"] for post in await _posts(env, "answer")] == ["coordinator"]


@pytest.mark.asyncio
async def test_dashboard_answer_writes_an_answer_post_by_the_user(contract):
    async with _env(contract) as env:
        job = await _open(env)
        asking, question_id = await _ask(env, job)
        status, _body = await _dashboard(
            env, f"/dashboard/api/jobs/{job['id']}/answer", {"answer": "two.py", "question_id": str(question_id)},
        )
        assert status == 200
        assert (await asking)[1] == {"answer": "two.py"}
        [answer] = await _posts(env, "answer")
        assert (answer["author_kind"], answer["author_job_id"], answer["body"], answer["mentions"]) == (
            "user", None, "two.py", [f"job:{job['id']}"],
        )


@pytest.mark.asyncio
async def test_host_job_closed_succeeded_gets_one_result_post_and_a_board_event(contract):
    async with _env(contract) as env:
        job = await _open(env)
        events = Events(contract.port)
        try:
            assert _close(env, job["id"], result="ERP reply")[0] == 200
            await events.expect("", "board")
        finally:
            events.close()
        [post] = await _posts(env, "result")
        assert (post["author_kind"], post["author_job_id"], post["phase"], post["body"], post["mentions"]) == (
            "job", job["id"], 1, "ERP reply", [],
        )
        status, again = _close(env, job["id"], result="again")
        assert (status, again["code"]) == (409, "invalid_state")
        assert len(await _posts(env, "result")) == 1


@pytest.mark.asyncio
@pytest.mark.parametrize("state", ["failed", "cancelled"])
async def test_host_job_closed_without_success_gets_no_result_post(contract, state):
    async with _env(contract) as env:
        events = Events(contract.port)
        try:
            # The open writes the phase row, so it has its own board event.
            job = await _open(env)
            await events.expect("", "board")
            events.frames.clear()
            if state == "cancelled":
                await _call(env, "cancel", {"job_id": job["id"]})
            else:
                assert _close(env, job["id"], state, "stopped")[0] == 200
            await events.expect(job["id"], "terminal")
            await asyncio.sleep(0.3)
            assert ("", "board") not in events.frames
        finally:
            events.close()
        assert await _posts(env, "result") == []


@pytest.mark.asyncio
async def test_succeeded_external_board_job_gets_one_result_post_and_a_board_event(worker_contract):
    async with _env(worker_contract) as env:
        await _prompt_post(env)
        events = Events(worker_contract.port)
        try:
            is_error, submitted = await _call(env, "submit", {
                "path": env.root, "agent": "worker", "prompt": "x", "session": "wave", "phase": 1,
            })
            assert not is_error, submitted
            job_id = submitted["job"]["id"]
            done = await wait_for_job(env.client, job_id, timeout_s=15)
            assert done["job"]["state"] == "succeeded"
            await events.expect("", "board")
        finally:
            events.close()
        [post] = await _posts(env, "result")
        assert (post["author_kind"], post["author_job_id"], post["phase"], post["body"]) == ("job", job_id, 1, done["result"])


@pytest.mark.asyncio
async def test_succeeded_job_without_a_board_phase_adds_no_post(worker_contract):
    async with _env(worker_contract) as env:
        _is_error, submitted = await _call(env, "submit", {"path": env.root, "agent": "advise", "prompt": "x"})
        done = await wait_for_job(env.client, submitted["job"]["id"], timeout_s=15)
        assert done["job"]["state"] == "succeeded"
        assert await _posts(env) == []


@pytest.mark.asyncio
async def test_host_routes_refuse_a_missing_wrong_or_host_job_token(contract):
    async with _env(contract) as env:
        job = await _open(env)
        token = _token(env, job["id"])
        for route, payload in (
            ("/host-jobs/open", bb_host_open_body(env.root)),
            ("/host-jobs/close", {"job_id": job["id"], "state": "succeeded", "result": "", "model": ""}),
        ):
            assert contract.http_request("POST", route, body=payload).status == 401
            for bearer in ("wrong", token):
                response = bb_host_post(contract, route, payload, token=bearer)
                assert response.status == 401, (route, response.body)
                assert token not in response.body.decode()
        assert _job_ids(env) == [job["id"]]
        assert _record(env, job["id"])["state"] == "running"
    logs = [contract.log_file, *contract.home.rglob("*.log*")]
    log = "".join(path.read_text(encoding="utf-8", errors="replace") for path in logs if path.is_file())
    assert token not in log


@pytest.mark.asyncio
async def test_close_replaces_the_model_alias_on_the_job_and_its_attempt(contract):
    async with _env(contract) as env:
        job = await _open(env)
        assert _close(env, job["id"], model="claude-resolved-1")[0] == 200
        _is_error, waited = await _call(env, "wait", {"job_ids": [job["id"]], "timeout_s": 0})
        assert waited["model"] == "claude-resolved-1"
        assert [a["model"] for a in _attempts(env, job["id"])] == ["claude-resolved-1"]
