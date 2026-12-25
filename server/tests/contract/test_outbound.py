"""Outbound connections and the Telegram bot token of the server under test."""

from __future__ import annotations

import json
import os
import socket
import subprocess
import threading
import time
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job, write_config
from tests.harness import process_group_kwargs, refract_command
from tests.launchers import install_launcher

BOT_TOKEN = "123456:CONTRACT-TOKEN"

ENV_DUMP_CLI = """
import json, os, pathlib, sys
if "--version" in sys.argv or "--help" in sys.argv:
    raise SystemExit(0)
sys.stdin.read()
pathlib.Path(os.environ["E2E_STATE_DIR"], "worker-env.json").write_text(json.dumps(dict(os.environ)))
print(json.dumps({"type": "result", "subtype": "success", "result": "ok", "session_id": "env-dump"}))
"""


class SwitchedDaemon(ContractDaemon):
    """A contract daemon with extra environment variables."""

    def __init__(self, tmp_path: Path, extra: dict[str, str]) -> None:
        super().__init__(tmp_path)
        self.extra = extra

    def env(self) -> dict[str, str]:
        return {**super().env(), **self.extra}


@pytest.fixture
def proxy() -> Iterator[tuple[str, list[str]]]:
    """An HTTPS proxy that records the first line of each connection and refuses it."""
    lines: list[str] = []
    listener = socket.create_server(("127.0.0.1", 0))

    def accept() -> None:
        while True:
            try:
                connection, _ = listener.accept()
            except OSError:
                return
            with connection:
                connection.settimeout(5)
                try:
                    lines.append(connection.recv(4096).decode("latin-1").split("\r\n")[0])
                    connection.sendall(b"HTTP/1.1 502 Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                except OSError:
                    continue

    threading.Thread(target=accept, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{listener.getsockname()[1]}", lines
    finally:
        listener.close()


def _signed_in(tmp_path: Path, proxy_url: str) -> dict[str, str]:
    """Return the environment of a user whose quota probes could send a request, through the proxy only."""
    claude, codex = tmp_path / "claude-home", tmp_path / "codex-home"
    for directory in (claude, codex):
        directory.mkdir()
    (claude / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {"accessToken": "fake"}}), encoding="utf-8")
    (codex / "auth.json").write_text(json.dumps({"tokens": {"access_token": "fake"}}), encoding="utf-8")
    return {
        "CLAUDE_CONFIG_DIR": str(claude), "CODEX_HOME": str(codex),
        "HTTPS_PROXY": proxy_url, "https_proxy": proxy_url, "NO_PROXY": "", "no_proxy": "",
    }


async def _run_job(daemon: ContractDaemon) -> None:
    async with daemon.mcp_session() as session:
        submitted = await call_tool_json(
            session, "submit", {"path": str(daemon.repo), "agent": "advise", "prompt": "outbound"})
        waited = await wait_for_job(session, submitted["job"]["id"], timeout_s=20)
        assert waited["job"]["state"] == "succeeded"


def _wait_until(condition: Callable[[], bool], timeout_s: float = 10.0) -> None:
    deadline = time.monotonic() + timeout_s
    while not condition():
        assert time.monotonic() < deadline, "the condition did not become true in time"
        time.sleep(0.05)


@pytest.mark.asyncio
async def test_the_harness_switches_stop_every_outbound_connection(tmp_path: Path, proxy) -> None:
    proxy_url, lines = proxy
    daemon = SwitchedDaemon(tmp_path, _signed_in(tmp_path, proxy_url))
    try:
        daemon.start()
        quotas = daemon.http_request("GET", "/dashboard/api/quotas?refresh=1").json()
        assert quotas["probing"] is False
        assert {entry["status"] for entry in quotas["providers"]} == {"disabled"}
        await _run_job(daemon)
    finally:
        daemon.stop()
    assert lines == []


def test_the_proxy_records_a_quota_probe(tmp_path: Path, proxy) -> None:
    """Without this case, a server that ignores the proxy variables would pass the case above."""
    proxy_url, lines = proxy
    daemon = SwitchedDaemon(tmp_path, {**_signed_in(tmp_path, proxy_url), "REFRACT_QUOTA_PROBE": "1"})
    try:
        daemon.start()
        quotas = daemon.http_request("GET", "/dashboard/api/quotas?refresh=1", timeout=60).json()
    finally:
        daemon.stop()
    assert quotas["probing"] is True
    assert sorted({line.split()[1] for line in lines}) == ["api.anthropic.com:443", "chatgpt.com:443"]


@pytest.mark.asyncio
async def test_the_bot_token_reaches_only_the_bot_api(tmp_path: Path) -> None:
    paths: list[str] = []

    class BotApi(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            self.rfile.read(int(self.headers.get("Content-Length", "0")))
            paths.append(self.path)
            time.sleep(0.2)
            body = b'{"ok": true, "result": []}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: object) -> None:
            pass

    api = ThreadingHTTPServer(("127.0.0.1", 0), BotApi)
    api.daemon_threads = True
    threading.Thread(target=api.serve_forever, daemon=True).start()
    daemon = SwitchedDaemon(tmp_path, {
        "REFRACT_TELEGRAM_BOT_TOKEN": BOT_TOKEN,
        "REFRACT_TELEGRAM_API_BASE_URL": f"http://127.0.0.1:{api.server_address[1]}",
        "REFRACT_LOG_LEVEL": "DEBUG",
    })
    write_config(daemon.home, port=daemon.port, extra_toml="\n[telegram]\nuser_id = 4242\n")
    dump = tmp_path / "env_dump_cli.py"
    dump.write_text(ENV_DUMP_CLI, encoding="utf-8")
    install_launcher(daemon.bin_dir, "claude", dump)
    try:
        daemon.start()
        _wait_until(lambda: bool(paths))
        await _run_job(daemon)
    finally:
        daemon.stop()
        api.shutdown()
        api.server_close()

    assert set(paths) == {f"/bot{BOT_TOKEN}/getUpdates"}
    worker_env = (daemon.state_dir / "worker-env.json").read_text(encoding="utf-8")
    assert "REFRACT_TELEGRAM_BOT_TOKEN" not in json.loads(worker_env)
    assert BOT_TOKEN not in worker_env
    written = [path for path in [daemon.log_file, *daemon.home.rglob("*")] if path.is_file()]
    assert daemon.db_path in written
    assert [path for path in written if BOT_TOKEN.encode() in path.read_bytes()] == []


def _start_bare(daemon: ContractDaemon) -> None:
    """Start the daemon as bare `refract`, with no subcommand."""
    with daemon.log_file.open("ab") as log:
        daemon.process = subprocess.Popen(
            refract_command(), cwd=daemon.repo, env=daemon.env(), stdout=log, stderr=subprocess.STDOUT,
            **process_group_kwargs(),
        )

    def answers() -> bool:
        assert daemon.process is not None and daemon.process.poll() is None, daemon.log_file.read_text(errors="replace")
        try:
            return daemon.http_request("GET", "/dashboard/api/jobs", timeout=1.0).status == 200
        except OSError:
            return False

    _wait_until(answers, timeout_s=45.0)


@pytest.mark.asyncio
@pytest.mark.parametrize("command", ["serve", "bare"])
async def test_the_daemon_keeps_refract_token_from_its_workers(tmp_path: Path, command: str) -> None:
    daemon = SwitchedDaemon(tmp_path, {
        "REFRACT_TOKEN": "inherited-coordinator-token",
        "SYNTHETIC_INHERITED_VALUE": "inherited-marker",
    })
    dump = tmp_path / "env_dump_cli.py"
    dump.write_text(ENV_DUMP_CLI, encoding="utf-8")
    install_launcher(daemon.bin_dir, "claude", dump)
    try:
        if command == "serve":
            daemon.start()
        else:
            _start_bare(daemon)
        await _run_job(daemon)
    finally:
        daemon.stop()
    worker_env = json.loads((daemon.state_dir / "worker-env.json").read_text(encoding="utf-8"))
    assert "REFRACT_TOKEN" not in worker_env
    assert worker_env["SYNTHETIC_INHERITED_VALUE"] == "inherited-marker"
    assert worker_env["REFRACT_ASK_URL"] == f"{daemon.base_url}/ask"
    assert worker_env["REFRACT_ASK_TOKEN"]


@pytest.fixture
def coordinator() -> Iterator[tuple[int, list[tuple[str, dict]], list[tuple[int, bytes]]]]:
    """A loopback coordinator: its port, the requests it got, and the reply that the test puts in the last list."""
    requests: list[tuple[str, dict]] = []
    replies: list[tuple[int, bytes]] = []

    class Coordinator(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append((self.path, json.loads(raw)))
            status, body = replies[0]
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Coordinator)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield server.server_address[1], requests, replies
    finally:
        server.shutdown()
        server.server_close()


def _worker_cli(home: Path, arguments: list[str], port: int, stdin: str = "") -> subprocess.CompletedProcess[str]:
    """Run a worker command whose environment names the coordinator at `port`."""
    env = {
        **os.environ, "REFRACT_HOME": str(home), "REFRACT_ASK_URL": f"http://127.0.0.1:{port}/ask",
        "REFRACT_ASK_TOKEN": "tok-secret",
    }
    return subprocess.run(
        [*refract_command(), *arguments], check=False, env=env, input=stdin, capture_output=True, text=True, encoding="utf-8",
        timeout=30,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )


@pytest.mark.parametrize(
    "reply",
    [
        (400, b'{"error":"steps must be a list of 1 to 12 items","code":"invalid_request"}'),
        (403, b'{"error":"Forbidden tok-secret","code":"forbidden"}'),
        None,
    ],
    ids=["http_400", "http_403_redacts_token", "connection_failed"],
)
def test_update_steps_errors_go_to_stderr_without_the_token(tmp_path: Path, coordinator, reply) -> None:
    port, requests, replies = coordinator
    if reply is None:
        with socket.socket() as closed:
            closed.bind(("127.0.0.1", 0))
            port = closed.getsockname()[1]
    else:
        replies.append(reply)
    result = _worker_cli(tmp_path, ["update-steps"], port, '{"steps":[{"title":"A","status":"done"}]}')
    assert (result.returncode, result.stdout) == (1, "")
    assert result.stderr.strip()
    assert "tok-secret" not in result.stderr
    assert len(requests) == (0 if reply is None else 1)


@pytest.mark.parametrize("command", ["ask", "update-steps"])
def test_a_host_job_command_uses_daemon_json_and_the_token_file(tmp_path: Path, coordinator, command: str) -> None:
    port, requests, replies = coordinator
    replies.append((200, b'{"ok": true, "answer": "use one.py"}'))
    (tmp_path / "daemon.json").write_text(
        json.dumps({"token": "daemon-secret", "host": "127.0.0.1", "port": port, "pid": 1}), encoding="utf-8")
    (tmp_path / "host-tokens").mkdir()
    (tmp_path / "host-tokens" / "host-job").write_text("host-token", encoding="utf-8")
    steps = [{"title": "Read files", "status": "in_progress"}]
    # The environment names a closed port and another token: --job must ignore both.
    if command == "ask":
        result = _worker_cli(tmp_path, ["ask", "--job", "host-job", "Which file?"], 1)
        expected = ("/ask", {"token": "host-token", "question": "Which file?"}), "use one.py\n"
    else:
        result = _worker_cli(tmp_path, ["update-steps", "--job", "host-job"], 1, json.dumps({"steps": steps}))
        expected = ("/steps", {"token": "host-token", "steps": steps}), ""
    assert (result.returncode, result.stdout) == (0, expected[1]), result.stderr
    assert requests == [expected[0]]
