"""Outbound connections and the Telegram bot token of the server under test."""

from __future__ import annotations

import json
import socket
import threading
import time
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job, write_config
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
