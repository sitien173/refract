"""Remote worker callbacks through the SSH reverse tunnel, with the fake ssh, the real supervisor, and the ask shim."""

from __future__ import annotations

import asyncio
import contextlib
import dataclasses
import json
import os
import sys
import time
from collections.abc import AsyncIterator
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import urlsplit

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.ask import ask_routes
from refract.api.http.common import DashboardState
from refract.api.http.steps import steps_routes
from refract.config.models import RemoteHostConfig
from refract.remote.transport import RunControl, run
from refract.runner.drivers import TUNNEL_REFUSED_NOTE
from refract.runtime import Runtime
from refract.scheduling.asks import AskAuthError, AskRegistry
from refract.scheduling.hub import Hub
from refract.store.database import Database
from tests.launchers import install_launcher
from tests.orchestration_helpers import config, repository
from tests.remote.test_remote_jobs import CLAUDE, REMOTE, remote_project

# Runs as the remote CLI: reports its ask env and the shim, then calls the daemon through the tunnel.
CALLER = r'''
import http.client, json, os, shutil, subprocess
from urllib.parse import urlsplit
url = os.environ.get("REFRACT_ASK_URL", "")
shim = shutil.which("refract")
report = {"url": url, "token": "REFRACT_ASK_TOKEN" in os.environ, "shim": shim or ""}
if shim:
    with open(os.path.join(os.path.dirname(shim), "refract"), "rb") as launcher:
        report["sh"] = launcher.read().decode()
if url and shim:
    parts = urlsplit(url)
    body = json.dumps({"token": os.environ["REFRACT_ASK_TOKEN"], "steps": [{"title": "Raw", "status": "done"}]})
    for name, host in (("own", parts.netloc), ("foreign", "evil.example")):
        connection = http.client.HTTPConnection(parts.hostname, parts.port, timeout=10)
        connection.request("POST", "/steps", body=body, headers={"Host": host, "Content-Type": "application/json"})
        report[name] = connection.getresponse().status
        connection.close()
    steps = subprocess.run([shim, "update-steps"], input=b'{"steps":[{"title":"Shim","status":"in_progress"}]}',
                           capture_output=True)
    report["steps"] = steps.returncode
    ask = subprocess.run([shim, "ask", "Which color?"], capture_output=True)
    report["ask"] = [ask.returncode, ask.stdout.decode().strip(), ask.stderr.decode().strip()]
print(json.dumps(report), flush=True)
'''

# A fake claude for the project host: reports steps and asks through the shim, then answers with the reply.
WORKER = r'''
import json, os, shutil, subprocess, sys
from pathlib import Path
if "--version" in sys.argv or "--help" in sys.argv:
    print("2.0.0 (Claude Code)")
    raise SystemExit(0)
flag = "--append-system-prompt-file"
shim = shutil.which("refract")
instructions = Path(sys.argv[sys.argv.index(flag) + 1]).read_text(encoding="utf-8") if flag in sys.argv else ""
record = {"instructions": instructions, "token": os.environ.get("REFRACT_ASK_TOKEN", "")}
answer = "no tunnel"
if shim and os.environ.get("REFRACT_ASK_URL"):
    subprocess.run([shim, "update-steps"], input=b'{"steps":[{"title":"Ask","status":"done"}]}', check=True)
    answer = subprocess.run([shim, "ask", "Which color?"], capture_output=True, text=True, check=True).stdout.strip()
Path(os.environ["FAKE_WORKER_RECORD"]).write_text(json.dumps(record), encoding="utf-8")
message = {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": answer}]}
print(json.dumps({"type": "assistant", "message": message}), flush=True)
print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": answer,
                  "session_id": "remote-ask-1"}), flush=True)
'''


@pytest.fixture
def ssh_bin(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    bin_dir = tmp_path / "ssh-bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    return bin_dir


@contextlib.asynccontextmanager
async def ask_server(state: DashboardState) -> AsyncIterator[int]:
    """Serve the worker routes on a free loopback port in this event loop."""
    app = Starlette(routes=[*ask_routes(state), *steps_routes(state)])
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    task = asyncio.create_task(server.serve())
    deadline = time.monotonic() + 10
    while not server.started:
        assert time.monotonic() < deadline, "uvicorn did not start"
        await asyncio.sleep(0.02)
    try:
        yield server.servers[0].sockets[0].getsockname()[1]
    finally:
        server.should_exit = True
        await task


def bound_token(tmp_path: Path) -> tuple[Database, AskRegistry, str, str]:
    database = Database(tmp_path / "refract.db")
    database.upsert_project(project_id="proj", root=str(tmp_path))
    database.create_job(job_id="job-1", project_id="proj", session="s", agent="impl", profile="balanced",
                        prompt="work", plan_json="{}", fresh=True)
    database.start_job("job-1")
    attempt_id = database.begin_attempt("job-1", "primary", "initial")
    registry = AskRegistry(database, Hub())
    return database, registry, "job-1", registry.issue_token("job-1", attempt_id=attempt_id)


async def call_through_tunnel(tmp_path: Path, port: int, token: str) -> tuple[object, dict]:
    remote = RemoteHostConfig("example", base_dir=str(tmp_path / "remote-base"))
    env = {"REFRACT_ASK_URL": f"http://127.0.0.1:{port}/ask", "REFRACT_ASK_TOKEN": token, "REFRACT_ASK_TIMEOUT_S": "30"}
    control = RunControl("job-1-1", (sys.executable, "-c", CALLER), str(tmp_path), env, deadline_s=60)
    stdout: list[str] = []

    async def collect(stream: str, text: str) -> None:
        if stream == "stdout":
            stdout.append(text)

    outcome = await run(remote, control, None, collect, cancel=None, reverse_port=port)
    return outcome, json.loads(stdout[-1])


async def answer_when_asked(registry: AskRegistry, job_id: str, answer: str) -> None:
    while not registry.has_pending(job_id):
        await asyncio.sleep(0.02)
    registry.deliver_answer(job_id, answer)


@pytest.mark.asyncio
async def test_tunneled_shim_asks_and_reports_steps_and_a_foreign_host_is_refused(tmp_path, ssh_bin):
    database, registry, job_id, token = bound_token(tmp_path)
    async with ask_server(DashboardState(runtime=SimpleNamespace(ask_registry=registry, config=SimpleNamespace(ask_timeout_s=30)))) as port:
        answering = asyncio.create_task(answer_when_asked(registry, job_id, "blue"))
        outcome, report = await call_through_tunnel(tmp_path, port, token)
        await asyncio.wait_for(answering, 5)
    url = urlsplit(report["url"])
    assert outcome.returncode == 0
    assert not outcome.tunnel_refused
    assert (url.hostname, url.path) == ("127.0.0.1", "/ask")
    assert url.port != port
    assert Path(report["shim"]).parent.name == "refract-bin"
    # Git Bash runs the extensionless sh launcher, so it needs LF line ends and forward slashes on Windows too.
    assert report["sh"].startswith("#!/bin/sh\nexec ")
    assert "\r" not in report["sh"] and "\\" not in report["sh"]
    assert (report["own"], report["foreign"]) == (200, 403)
    assert report["steps"] == 0
    assert report["ask"][:2] == [0, "blue"]
    assert database.job_steps(job_id) == [{"title": "Shim", "status": "in_progress"}]
    database.close()


@pytest.mark.asyncio
async def test_revoked_token_is_refused_through_the_tunnel(tmp_path, ssh_bin):
    database, registry, job_id, token = bound_token(tmp_path)
    registry.revoke_token(job_id)
    async with ask_server(DashboardState(runtime=SimpleNamespace(ask_registry=registry, config=SimpleNamespace(ask_timeout_s=30)))) as port:
        _, report = await call_through_tunnel(tmp_path, port, token)
    assert report["own"] == 403
    assert report["steps"] == 1
    assert report["ask"][0] == 1
    assert "HTTP 403" in report["ask"][2]
    assert not registry.has_pending(job_id)
    database.close()


@pytest.mark.asyncio
async def test_refused_tunnel_runs_without_ask_env(tmp_path, ssh_bin, monkeypatch):
    monkeypatch.setenv("FAKE_SSH_REFUSE_FORWARD", "1")
    outcome, report = await call_through_tunnel(tmp_path, 9, "secret-token")
    assert outcome.returncode == 0
    assert outcome.tunnel_refused
    assert (report["url"], report["token"]) == ("", False)
    assert Path(report["shim"]).parent.name == "refract-bin"


def host_worker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """Put the fake claude on PATH, where the supervisor on the project host finds it."""
    bin_dir = tmp_path / "worker-bin"
    bin_dir.mkdir()
    script = tmp_path / "worker.py"
    script.write_text(WORKER, encoding="utf-8")
    install_launcher(bin_dir, "claude", script)
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    record = tmp_path / "worker-record.json"
    monkeypatch.setenv("FAKE_WORKER_RECORD", str(record))
    return record


@pytest.mark.asyncio
async def test_remote_job_asks_a_pending_question_and_reports_steps(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    record = host_worker(tmp_path, monkeypatch)
    state = DashboardState()
    async with ask_server(state) as port:
        runtime = Runtime(dataclasses.replace(config(tmp_path / "home", (CLAUDE,), (REMOTE,)), port=port))
        state.runtime = runtime
        project = await remote_project(runtime, root)
        await runtime.start()
        try:
            submitted = await runtime.submit(project.id, "impl", "task")
            deadline = time.monotonic() + 30
            while (pending := runtime.ask_registry.get_pending(submitted.job_id)) is None:
                assert time.monotonic() < deadline, "the remote worker did not ask"
                await asyncio.sleep(0.05)
            assert pending.text == "Which color?"
            await runtime.job_answer(submitted.job_id, "blue")
            job = await runtime.wait(submitted.job_id, 30)
            assert job.state == "succeeded", job
            assert job.result.text == "blue"
            assert runtime.database.job_steps(submitted.job_id) == [{"title": "Ask", "status": "done"}]
            seen = json.loads(record.read_text(encoding="utf-8"))
            assert "refract update-steps" in seen["instructions"]
            with pytest.raises(AskAuthError):
                runtime.ask_registry.validate_token(seen["token"])
        finally:
            await runtime.close()


@pytest.mark.asyncio
async def test_remote_job_with_a_refused_tunnel_runs_and_notes_it(tmp_path, monkeypatch, ssh_bin):
    monkeypatch.setenv("FAKE_SSH_REFUSE_FORWARD", "1")
    root = repository(tmp_path)
    record = host_worker(tmp_path, monkeypatch)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "succeeded", job
        assert job.result.text == f"no tunnel\n\n{TUNNEL_REFUSED_NOTE}"
        assert json.loads(record.read_text(encoding="utf-8"))["token"] == ""
    finally:
        await runtime.close()
