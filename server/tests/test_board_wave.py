"""A 2-phase wave on one directory outside Git: claims, board talk, a barrier, and diff attribution."""

from __future__ import annotations

import asyncio
import json
import os
import sys
from contextlib import suppress
from pathlib import Path

import pytest
import uvicorn
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from tests.cli_stub import FAKE_CLI
from tests.contract.conftest import _free_loopback_port
from tests.launchers import install_launcher

PHASES = [
    {"number": 1, "title": "One", "files": ["one"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["two"], "depends_on": []},
]


def _config(port: int) -> str:
    return f"""schema_version = 4

[daemon]
host = "127.0.0.1"
port = {port}
max_jobs = 4
default_profile = "wave"

[[targets]]
id = "primary"
backend = "claude"

[profiles.wave]
worker = "primary"
review = "primary"
advise = "primary"
general = "primary"
"""


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    payload = json.loads(response.content[0].text)
    assert not response.is_error, payload
    return payload


def _fake_claude(tmp_path: Path) -> Path:
    result = json.dumps({"type": "result", "subtype": "success", "result": "worker finished", "session_id": "sess-wave"})
    config = tmp_path / "fake-claude.json"
    config.write_text(json.dumps({
        "name": "claude",
        "lines": [result],
        "when_prompt_contains": {
            "PHASE-ONE": {
                "write_files": {"one/a.txt": "one\n", "stray.txt": "stray\n"},
                "board_prompt_file": str(tmp_path / "prompt-1.txt"),
                "board_posts": [{"kind": "message", "body": "Phase one wrote one/a.txt.", "to": "phase:2"}],
            },
            "PHASE-TWO": {
                "write_files": {"two/b.txt": "two\n"},
                "board_prompt_file": str(tmp_path / "prompt-2.txt"),
                "board_posts": [{"kind": "note", "body": "Phase two needs a decision.", "to": "role:coordinator,phase:1"}],
            },
        },
    }), encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "claude", FAKE_CLI, [str(config)])
    return bin_dir


@pytest.mark.asyncio
async def test_two_phase_wave_outside_git_talks_on_the_board_and_attributes_the_diff(tmp_path, monkeypatch):
    from mcp.client.session import ClientSession
    from mcp.shared.memory import create_client_server_memory_streams

    from refract.api.mcp import app as server

    root = tmp_path / "plain"
    root.mkdir()
    (root / "README.md").write_text("plain project\n", encoding="utf-8")
    bin_dir = _fake_claude(tmp_path)
    monkeypatch.setenv("PATH", os.pathsep.join([str(bin_dir), str(Path(sys.executable).parent), os.environ.get("PATH", "")]))
    port = _free_loopback_port()
    home = tmp_path / "refract-home"
    home.mkdir()
    config_path = home / "config.toml"
    config_path.write_text(_config(port), encoding="utf-8")
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server, "configure_logging", lambda _settings: None)

    state = DashboardState()
    instance = server.create_mcp(server.load_config(config_path), state=state)
    http = uvicorn.Server(uvicorn.Config(Starlette(routes=register_dashboard_routes(state)), host="127.0.0.1", port=port, log_level="warning"))
    http.install_signal_handlers = lambda: None
    http_task = asyncio.create_task(http.serve())
    lowlevel = instance._lowlevel_server
    try:
        while not http.started:
            await asyncio.sleep(0.01)
        async with create_client_server_memory_streams() as (client_streams, server_streams):
            mcp_task = asyncio.create_task(lowlevel.run(*server_streams, lowlevel.create_initialization_options()))
            try:
                async with ClientSession(*client_streams) as client:
                    await client.initialize()
                    base = {"path": str(root), "slug": "wave"}
                    await _call(client, "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
                    await _call(client, "board_write", {
                        **base, "op": "claims", "expected_revision": 1, "data": {"claims": {"1": ["one"], "2": ["two"]}},
                    })
                    for phase, text in ((1, "Write one/a.txt."), (2, "Write two/b.txt.")):
                        await _call(client, "board_post", {**base, "kind": "prompt", "phase": phase, "body": text})
                    wave_base = (await _call(client, "checkpoint", {**base, "op": "capture", "label": "wave-base"}))["checkpoint"]
                    jobs = {}
                    for phase, marker in ((1, "PHASE-ONE"), (2, "PHASE-TWO")):
                        submitted = await _call(client, "submit", {
                            "path": str(root), "agent": "worker", "session": "wave", "phase": phase, "fresh": True,
                            "prompt": f"{marker}: run refract board prompt and do the phase.",
                        })
                        jobs[phase] = submitted["job"]["id"]
                    for job_id in jobs.values():
                        waited = await _call(client, "wait", {"job_ids": [job_id], "timeout_s": 60})
                        assert waited["job"]["state"] == "succeeded", waited
                    wave_end = (await _call(client, "checkpoint", {**base, "op": "capture", "label": "wave-end"}))["checkpoint"]
                    diffed = await _call(client, "checkpoint", {
                        **base, "op": "diff", "base": wave_base["id"], "target": wave_end["id"],
                    })
                    read = await _call(client, "board_read", base)
            finally:
                mcp_task.cancel()
                with suppress(asyncio.CancelledError):
                    await mcp_task
    finally:
        http.should_exit = True
        await http_task

    assert {item["path"]: item["phase"] for item in diffed["changed"]} == {"one/a.txt": 1, "stray.txt": None, "two/b.txt": 2}
    assert diffed["unclaimed"] == ["stray.txt"]
    assert (tmp_path / "prompt-1.txt").read_text(encoding="utf-8").strip() == "Write one/a.txt."
    assert (tmp_path / "prompt-2.txt").read_text(encoding="utf-8").strip() == "Write two/b.txt."
    job_posts = [post for post in read["posts"] if post["author_kind"] == "job"]
    worker_posts = {post["author_job_id"]: post for post in job_posts if post["kind"] != "result"}
    assert [sum(1 for post in job_posts if post["author_job_id"] == jobs[phase] and post["kind"] == "result") for phase in (1, 2)] == [1, 1]
    assert worker_posts[jobs[1]]["phase"] == 1
    assert worker_posts[jobs[1]]["mentions"] == ["phase:2"]
    assert worker_posts[jobs[2]]["kind"] == "note"
    assert worker_posts[jobs[2]]["mentions"] == ["phase:1", "role:coordinator"]
