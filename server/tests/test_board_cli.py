"""Black-box tests for refract board prompt, context, and post, and for the --job option."""

from __future__ import annotations

import asyncio
import json
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable, Iterator, Mapping
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job
from tests.harness import process_group_kwargs, refract_command
from tests.launchers import install_launcher

TOKEN = "secret-worker-token"
HOST_TOKEN = "host-file-token"
MORE = "more posts remain: run refract board context again\n"


@dataclass
class Request:
    method: str
    path: str
    headers: dict[str, str]
    body: bytes

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))


class FakeDaemon:
    """A loopback HTTP server that records each request and answers with reply(request) -> (status, body)."""

    def __init__(self) -> None:
        self.requests: list[Request] = []
        self.reply: Callable[[Request], tuple[int, Any]] = lambda _request: (200, {})
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def _serve(self) -> None:
                length = int(self.headers.get("Content-Length") or 0)
                headers = {name.lower(): value for name, value in self.headers.items()}
                request = Request(self.command, self.path, headers, self.rfile.read(length))
                fake.requests.append(request)
                status, body = fake.reply(request)
                raw = body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_GET = do_POST = _serve

            def log_message(self, *_args: object) -> None:
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_port
        self.url = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def fake_daemon() -> Iterator[FakeDaemon]:
    fake = FakeDaemon()
    yield fake
    fake.close()


daemon = pytest.fixture(fake_daemon, name="daemon")


@dataclass
class Result:
    code: int
    out: str
    err: str


def cli_env(extra: Mapping[str, str] | None = None) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith("REFRACT_ASK_")}
    env.update(PYTHONUTF8="1", NO_PROXY="*", REFRACT_NO_UPDATE_CHECK="1")
    env.update(extra or {})
    return env


def run_cli(*argv: str, env: Mapping[str, str] | None = None, stdin: bytes = b"") -> Result:
    done = subprocess.run(
        [*refract_command(), *argv], env=cli_env(env), input=stdin, capture_output=True, timeout=60, check=False,
    )
    text = [raw.decode("utf-8").replace("\r\n", "\n") for raw in (done.stdout, done.stderr)]
    return Result(done.returncode, *text)


def ask_env(daemon: FakeDaemon) -> dict[str, str]:
    return {"REFRACT_ASK_URL": f"{daemon.url}/ask", "REFRACT_ASK_TOKEN": TOKEN}


def bb_host_job(tmp_path: Path, port: int, *, host: str = "127.0.0.1", write: bool = True) -> dict[str, str]:
    """A home with a daemon.json and the token file of the job "host-job", and decoy ask variables."""
    (tmp_path / "daemon.json").write_text(json.dumps({"token": "daemon-secret", "host": host, "port": port, "pid": 1}))
    if write:
        (tmp_path / "host-tokens").mkdir(exist_ok=True)
        (tmp_path / "host-tokens" / "host-job").write_text(HOST_TOKEN)
    return {
        "REFRACT_HOME": str(tmp_path),
        "REFRACT_ASK_URL": "http://127.0.0.1:1/ask",
        "REFRACT_ASK_TOKEN": "env-decoy-token",
    }


def host_job(
    monkeypatch, tmp_path, job_id: str = "host-job", *, host: str = "127.0.0.1", port: int = 9123, write: bool = True,
) -> str:
    """For the in-process tests of other modules: a REFRACT_HOME with a daemon.json and a host job token file."""
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    (tmp_path / "daemon.json").write_text(json.dumps({"token": "daemon-secret", "host": host, "port": port, "pid": 1}))
    if write:
        (tmp_path / "host-tokens").mkdir(exist_ok=True)
        (tmp_path / "host-tokens" / job_id).write_text(HOST_TOKEN)
    monkeypatch.setenv("REFRACT_ASK_URL", "http://127.0.0.1:1/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "env-decoy-token")
    return job_id


def _post(**fields: Any) -> dict[str, Any]:
    base = {
        "id": 3, "phase": 2, "author_kind": "job", "author_job_id": "job-1", "kind": "message",
        "body": "hello\n", "mentions": ["phase:2"], "created_at": "2026-12-19T00:00:00Z",
    }
    return {**base, **fields}


def _run(daemon: FakeDaemon, argv: list[str], reply: Any, stdin: bytes = b"", status: int = 200) -> Result:
    daemon.reply = lambda _request: (status, reply)
    return run_cli(*argv, env=ask_env(daemon), stdin=stdin)


def test_board_prompt_prints_the_prompt_body(daemon):
    result = _run(daemon, ["board", "prompt"], {"post": _post(kind="prompt", body="Do phase 2.\n")})
    assert (result.code, result.out) == (0, "Do phase 2.\n")
    assert daemon.requests[0].path == "/board/prompt"
    assert daemon.requests[0].json() == {"token": TOKEN}


def test_board_context_prints_each_post_and_the_more_line(daemon):
    posts = [_post(), _post(id=4, phase=None, author_kind="coordinator", author_job_id=None, kind="decision", body="ok", mentions=[])]
    result = _run(daemon, ["board", "context"], {"board": "wave", "posts": posts, "more": False})
    shown = (
        "--- post 3 phase 2 message from job:job-1 to phase:2 at 2026-12-19T00:00:00Z\nhello\n"
        "--- post 4 phase - decision from coordinator at 2026-12-19T00:00:00Z\nok\n"
    )
    assert (result.code, result.out) == (0, shown)
    assert daemon.requests[0].path == "/board/context"
    result = _run(daemon, ["board", "context"], {"board": "wave", "posts": posts, "more": True})
    assert (result.code, result.out) == (0, shown + MORE)


def test_board_read_is_removed(daemon):
    assert _run(daemon, ["board", "read"], {}).code == 2
    assert daemon.requests == []


@pytest.mark.parametrize("daemon_host", ["127.0.0.1", "localhost", "0.0.0.0"])
def test_board_commands_with_job_use_daemon_json_and_the_token_file(daemon, tmp_path, daemon_host):
    env = bb_host_job(tmp_path, daemon.port, host=daemon_host)
    daemon.reply = lambda _request: (200, {"post": _post(kind="prompt", body="Do it.\n")})
    result = run_cli("board", "prompt", "--job", "host-job", env=env)
    assert (result.code, result.out) == (0, "Do it.\n")
    daemon.reply = lambda _request: (200, {"posts": [_post()], "more": False})
    result = run_cli("board", "context", "--job", "host-job", env=env)
    assert result.code == 0 and "hello" in result.out
    daemon.reply = lambda _request: (200, {"post": {"id": 9}})
    result = run_cli("board", "post", "--kind", "note", "--job", "host-job", env=env, stdin=b"done\n")
    assert (result.code, result.out) == (0, "post 9\n")
    assert [request.path for request in daemon.requests] == ["/board/prompt", "/board/context", "/board/post"]
    assert daemon.requests[0].json() == {"token": HOST_TOKEN}
    assert daemon.requests[2].json() == {"token": HOST_TOKEN, "kind": "note", "body": "done\n", "mentions": []}


@pytest.mark.parametrize("failure", ["bad_id", "missing_file", "empty_file", "non_loopback", "no_daemon_file"])
def test_board_job_errors_exit_one_without_a_request_or_the_token(daemon, tmp_path, failure):
    env = bb_host_job(
        tmp_path, daemon.port, host="192.0.2.10" if failure == "non_loopback" else "127.0.0.1",
        write=failure not in {"missing_file", "empty_file"},
    )
    job = "host-job"
    if failure == "empty_file":
        (tmp_path / "host-tokens").mkdir()
        (tmp_path / "host-tokens" / job).write_text("  \n")
    if failure == "no_daemon_file":
        (tmp_path / "daemon.json").unlink()
    if failure == "bad_id":
        job = "../" + job
    result = run_cli("board", "context", "--job", job, env=env)
    assert (result.code, result.out) == (1, "")
    assert daemon.requests == []
    assert result.err.strip()
    for secret in (HOST_TOKEN, "daemon-secret", "env-decoy-token"):
        assert secret not in result.err


def test_board_job_http_error_hides_the_host_token(daemon, tmp_path):
    daemon.reply = lambda _request: (403, {"error": f"bad {HOST_TOKEN}"})
    result = run_cli("board", "prompt", "--job", "host-job", env=bb_host_job(tmp_path, daemon.port))
    assert result.code == 1
    assert result.err == "Board request failed: HTTP 403\n"


def test_board_post_sends_utf8_stdin_and_mentions(daemon):
    body = "Ghi chú: xong 日本語\n"
    result = _run(
        daemon, ["board", "post", "--kind", "note", "--to", "phase:2, role:review"], {"post": {"id": 7}},
        stdin=body.encode("utf-8"),
    )
    assert (result.code, result.out) == (0, "post 7\n")
    assert daemon.requests[0].path == "/board/post"
    assert daemon.requests[0].json() == {
        "token": TOKEN, "kind": "note", "body": body, "mentions": ["phase:2", "role:review"],
    }


@pytest.mark.parametrize("kind", ["prompt", "journal"])
def test_board_post_rejects_other_kinds(daemon, kind):
    assert _run(daemon, ["board", "post", "--kind", kind], {}, stdin=b"body").code == 2
    assert daemon.requests == []


@pytest.mark.parametrize("failure", ["missing_env", "bad_url", "http_token", "connection", "bad_reply", "bad_stdin"])
def test_board_errors_exit_one_without_the_token(daemon, failure):
    env = ask_env(daemon)
    daemon.reply = lambda _request: (403, {"error": f"bad {TOKEN}"}) if failure == "http_token" else (200, {"unexpected": True})
    if failure == "bad_url":
        env["REFRACT_ASK_URL"] = "ftp://host/ask"
    if failure == "connection":
        env["REFRACT_ASK_URL"] = "http://127.0.0.1:1/ask"
    if failure == "missing_env":
        del env["REFRACT_ASK_TOKEN"]
    argv = ["board", "post", "--kind", "note"] if failure == "bad_stdin" else ["board", "prompt"]
    result = run_cli(*argv, env=env, stdin=b"\xff" if failure == "bad_stdin" else b"text")
    assert (result.code, result.out) == (1, "")
    assert result.err.strip()
    assert TOKEN not in result.err


# The command lines that server/CLI_ARGUMENTS.md pins


def _documented_commands() -> list[tuple[str, ...]]:
    text = (Path(__file__).resolve().parents[1] / "CLI_ARGUMENTS.md").read_text(encoding="utf-8")
    found = set()
    for synopsis in re.findall("\x60refract ([a-z][^\x60]*)\x60", " ".join(text.split())):
        words = synopsis.split()
        names = [words[0]]
        if words[0] in {"board", "memory", "service"} and len(words) > 1 and words[1].isalpha():
            names.append(words[1])
        found.add((*names, *re.findall(r"--[a-z][a-z-]*", synopsis)))
    return sorted(found)


@pytest.mark.parametrize("command", _documented_commands(), ids=" ".join)
def test_each_documented_command_and_flag_is_in_the_help(command):
    names = [word for word in command if not word.startswith("--")]
    result = run_cli(*names, "--help")
    assert result.code == 0, result.err
    for flag in command[len(names):]:
        assert flag in result.out, flag


# The pinned worker texts, as a real daemon and its worker give them

# The worker of the next test runs the command with the ask variables that the daemon gave to it.
_PINNING_WORKER = """
import json, os, subprocess, sys
if "--version" in sys.argv or "--help" in sys.argv:
    raise SystemExit(0)
done = {}
for name, argv in (("ask", ["ask", "Which port?"]),):
    run = subprocess.run(["refract", *argv], capture_output=True, text=True)
    done[name] = [run.returncode, run.stdout, run.stderr]
with open(os.path.join(os.environ["E2E_STATE_DIR"], "pins.json"), "w", encoding="utf-8") as out:
    json.dump(done, out)
print(json.dumps({"type": "result", "subtype": "success", "result": "done", "session_id": "pins"}))
"""


async def _run_phase_two(contract: ContractDaemon) -> str:
    """Run phase 2 of a board to its end."""
    board = {"path": str(contract.repo), "slug": "pins"}
    phases = [
        {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
        {"number": 2, "title": "Two", "files": ["two"], "depends_on": [1]},
    ]
    async with contract.mcp_session() as session:
        await call_tool_json(session, "board_write", {**board, "op": "create", "data": {"phases": phases}})
        submitted = await call_tool_json(session, "submit", {
            "path": str(contract.repo), "session": "pins", "phase": 2, "agent": "worker", "prompt": "Do phase 2.",
        })
        assert "job" in submitted, submitted
        job_id = str(submitted["job"]["id"])
        deadline = time.monotonic() + 60
        while not (contract.state_dir / "pins.json").exists():
            assert time.monotonic() < deadline, await wait_for_job(session, job_id, timeout_s=0)
            await asyncio.sleep(0.1)
        return job_id


def test_a_real_daemon_gives_the_pinned_worker_texts(tmp_path: Path) -> None:
    contract = ContractDaemon(tmp_path)
    config = contract.config_path.read_text(encoding="utf-8")
    contract.config_path.write_text(config.replace("ask_timeout_s = 15", "ask_timeout_s = 3"), encoding="utf-8")
    script = tmp_path / "pinning_worker.py"
    script.write_text(_PINNING_WORKER, encoding="utf-8")
    for name in ("claude", "agy", "codex", "pi"):
        install_launcher(contract.bin_dir, name, script)
    watched = tmp_path / "watch.out"

    def seen() -> str:
        return watched.read_text(encoding="utf-8", errors="replace")

    contract.start()
    try:
        with watched.open("wb") as out:
            watch = subprocess.Popen(
                [*refract_command(), "watch", "--path", str(contract.repo)], env=cli_env(contract.env()), stdout=out,
                stderr=subprocess.STDOUT, **process_group_kwargs(),
            )
        try:
            job_id = asyncio.run(_run_phase_two(contract))
            done = json.loads((contract.state_dir / "pins.json").read_text(encoding="utf-8"))
            assert done["ask"][:2] == [0, "No answer from coordinator; use your best judgment or end with BLOCKED.\n"], done
            expected = f'call wait(job_ids=["{job_id}"], timeout_s=0)'
            deadline = time.monotonic() + 30
            while expected not in seen():
                assert time.monotonic() < deadline, seen()
                time.sleep(0.1)
            assert f"refract job {job_id} worker " in seen(), seen()
        finally:
            watch.kill()
            watch.wait()
    finally:
        contract.stop()
