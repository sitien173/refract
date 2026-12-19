from __future__ import annotations

import asyncio
import json
import os
import subprocess
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from refract.config.catalog import Catalog
from refract.config.load import load_project_config
from refract.config.models import DaemonConfig, RemoteHostConfig, TargetConfig
from refract.models import OrchestrationError
from refract.remote.paths import format_remote_path
from refract.remote.transport import RemoteError, call
from refract.runner.projects import resolve_project
from refract.store.database import Database
from tests.launchers import install_launcher
from tests.test_mcp_schema_contract import _call, _connected_client


@pytest.mark.asyncio
async def test_probe_and_read_through_ssh(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / "repo"
    repo.mkdir()
    await asyncio.to_thread(subprocess.run, ["git", "init", str(repo)], check=True, capture_output=True)
    (repo / "sample").write_text("hello", encoding="utf-8")
    host = RemoteHostConfig("example")
    result = await call(host, "probe", {"path": str(repo), "backends": ["missing-refract-cli"]}, timeout_s=10)
    assert Path(str(result["git_root"])) == repo
    assert result["os"] in {"posix", "nt"}
    assert result["platform"] and result["python"] and result["git"]
    assert result["backends"]["missing-refract-cli"]["present"] is False
    result = await call(host, "read", {"root": str(repo), "names": ["sample", "missing"]}, timeout_s=10)
    assert result["files"]["sample"] == "aGVsbG8="
    assert result["files"]["missing"] is None
    with pytest.raises(RemoteError):
        await call(host, "read", {"root": str(repo), "names": ["../outside"]}, timeout_s=10)
    with pytest.raises(RemoteError):
        await call(host, "probe", {"path": str(tmp_path)}, timeout_s=10)


@pytest.mark.asyncio
async def test_list_registers_remote_root(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / "repo"
    repo.mkdir()
    await asyncio.to_thread(subprocess.run, ["git", "init", str(repo)], check=True, capture_output=True)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        result = await _call(client, "list", {"path": format_remote_path("example", repo.as_posix())})
        assert "error" not in result
        assert runtime.database.projects()[0].root == format_remote_path("example", repo.as_posix())


@pytest.mark.asyncio
async def test_overview_displays_remote_project_without_local_git(tmp_path, monkeypatch):
    from types import SimpleNamespace

    from starlette.applications import Starlette

    from refract.api.http.common import DashboardState
    from refract.api.http.routes import register_dashboard_routes
    from tests.test_dashboard_api import api_request

    db = Database(tmp_path / "overview.db")
    try:
        root = format_remote_path("example", "/srv/project")
        project = db.upsert_project(project_id="remote", root=root)
        db.create_job(job_id="job", project_id=project.id, agent="impl", profile="base",
                      prompt="test", plan_json="{}", session="session")

        def fail_git(*args, **kwargs):
            raise AssertionError("overview must not start local Git")

        class NoLookup:
            def lookup(self, path):
                raise AssertionError(f"overview must not look up {path}")

        monkeypatch.setattr(subprocess, "run", fail_git)
        state = DashboardState(runtime=SimpleNamespace(database=db, ask_registry=None), repos=NoLookup())
        app = Starlette(routes=register_dashboard_routes(state))
        status, body, _ = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        assert body["active"][0]["project_root"] == root
        assert body["active"][0]["branch"] is None
    finally:
        db.close()


@pytest.mark.asyncio
async def test_list_redacts_remote_overlay_connection_failure(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / "repo"
    repo.mkdir()
    await asyncio.to_thread(subprocess.run, ["git", "init", str(repo)], check=True, capture_output=True)

    async def fail_read(*args, **kwargs):
        raise RemoteError("ssh_failed", "secret ssh stderr")

    monkeypatch.setattr("refract.config.catalog.call", fail_read)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        result = await _call(client, "list", {"path": format_remote_path("example", repo.as_posix())})
        assert result["error"]["code"] == "invalid_path"
        assert "could not be reached" in result["error"]["message"]
        assert "retry" in result["error"]["next_action"].lower()
        assert "secret" not in str(result)


def test_remote_errors_distinguish_connection_from_non_git(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    db = Database(tmp_path / "db")
    try:
        config = DaemonConfig(home=tmp_path, remotes={name: RemoteHostConfig(name) for name in ("unknown-host", "example")})
        with pytest.raises(OrchestrationError) as unreachable:
            resolve_project(db, config, format_remote_path("unknown-host", tmp_path.as_posix()))
        assert unreachable.value.code == "invalid_path"
        assert "could not be reached" in str(unreachable.value)
        assert "retry" in unreachable.value.next_action.lower()
        with pytest.raises(OrchestrationError) as nongit:
            resolve_project(db, config, format_remote_path("example", tmp_path.as_posix()))
        assert nongit.value.code == "invalid_path"
        assert "not inside a Git repository" in str(nongit.value)
    finally:
        db.close()


def test_undeclared_remote_is_an_invalid_path(tmp_path):
    db = Database(tmp_path / "db")
    try:
        with pytest.raises(OrchestrationError) as caught:
            resolve_project(db, DaemonConfig(home=tmp_path), format_remote_path("nowhere", tmp_path.as_posix()))
        assert caught.value.code == "invalid_path"
        assert "[[remotes]]" in caught.value.next_action
    finally:
        db.close()


def test_remote_project_resolution(tmp_path, monkeypatch):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    repo = tmp_path / "repo"
    repo.mkdir()
    subprocess.run(["git", "init", str(repo)], check=True, capture_output=True)
    db = Database(tmp_path / "db")
    try:
        remotes = {"example": RemoteHostConfig("example")}
        project = resolve_project(db, DaemonConfig(home=tmp_path, remotes=remotes), format_remote_path("example", repo.as_posix()))
        assert project.root == format_remote_path("example", repo.as_posix())
        config_dir = repo / ".refract"
        config_dir.mkdir()
        (config_dir / "config.toml").write_text('[[targets]]\nid = "a"\nenv = { X = "remote" }\n')
        base = DaemonConfig(home=tmp_path, targets=(TargetConfig(id="a", backend="codex"),), remotes=remotes)
        catalog = Catalog(base, threading.RLock(), lambda config: None)
        assert catalog.for_root(project.root).targets[0].env["X"] == "remote"
        assert load_project_config(project.root, base).targets[0].env["X"] == "remote"
        with pytest.raises(OrchestrationError) as error:
            resolve_project(db, base, format_remote_path("example", tmp_path.as_posix()))
        assert error.value.code == "invalid_path"
        with pytest.raises(OrchestrationError) as error:
            resolve_project(db, base, format_remote_path("unknown-host", repo.as_posix()))
        assert error.value.code == "invalid_path"
        marker = tmp_path / "ssh-marker"
        monkeypatch.setenv("FAKE_SSH_MARKER", str(marker))
        local = resolve_project(db, base, str(repo))
        assert not marker.exists()
        assert local.root == repo.as_posix()
    finally:
        db.close()


USAGE_BODY = b'{"five_hour": {"utilization": 42}}'


@pytest.fixture
def usage_server(monkeypatch: pytest.MonkeyPatch) -> Iterator[tuple[str, list[dict[str, str]]]]:
    seen: list[dict[str, str]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            seen.append({"path": self.path, **{key.lower(): value for key, value in self.headers.items()}})
            self.send_response(401 if self.path == "/expired" else 200)
            self.send_header("Content-Length", str(len(USAGE_BODY)))
            self.end_headers()
            self.wfile.write(USAGE_BODY)

        def log_message(self, *args: object) -> None:
            return None

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    for name in ("NO_PROXY", "no_proxy"):
        monkeypatch.setenv(name, "127.0.0.1")
    try:
        yield f"http://127.0.0.1:{server.server_port}", seen
    finally:
        server.shutdown()
        server.server_close()


@pytest.mark.asyncio
async def test_quota_operation_reads_the_host_logins(tmp_path, monkeypatch, usage_server):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    claude_home, codex_home = tmp_path / "claude", tmp_path / "codex"
    claude_home.mkdir()
    codex_home.mkdir()
    (claude_home / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {"accessToken": "claude-secret"}}))
    (codex_home / "auth.json").write_text(json.dumps({"tokens": {"access_token": "codex-secret", "account_id": "acct"}}))
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(claude_home))
    monkeypatch.setenv("CODEX_HOME", str(codex_home))
    base, seen = usage_server
    host = RemoteHostConfig("example")

    async def quota(provider: str, path: str = "/usage") -> dict[str, object]:
        return await call(host, "quota", {"provider": provider, "url": base + path, "user_agent": "refract/test"}, timeout_s=30)

    replies = [await quota("claude"), await quota("codex")]
    assert [(reply["status"], reply["body"]) for reply in replies] == [("ok", USAGE_BODY.decode())] * 2
    assert (seen[0]["authorization"], seen[0]["anthropic-beta"], seen[0]["user-agent"]) == (
        "Bearer claude-secret", "oauth-2025-04-20", "refract/test")
    assert (seen[1]["authorization"], seen[1]["chatgpt-account-id"]) == ("Bearer codex-secret", "acct")
    assert (await quota("claude", "/expired"))["status"] == "login_expired"
    (claude_home / ".credentials.json").unlink()
    missing = await quota("claude")
    assert missing["status"] == "no_login"
    assert "secret" not in json.dumps([*replies, missing])
