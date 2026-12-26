"""A 2-phase wave on one directory outside Git: claims, board talk, a barrier, and diff attribution."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.cli_stub import FAKE_CLI
from tests.contract.conftest import ContractDaemon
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


def _fake_claude(tmp_path: Path, bin_dir: Path) -> None:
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
    install_launcher(bin_dir, "claude", FAKE_CLI, [str(config)])


@pytest.fixture
def wave_daemon(tmp_path):
    """A daemon whose `claude` is the fake CLI that writes files and posts to the board as each phase."""
    daemon = ContractDaemon(tmp_path)
    _fake_claude(tmp_path, daemon.bin_dir)
    daemon.config_path.write_text(_config(daemon.port), encoding="utf-8")
    try:
        daemon.start()
        yield daemon
    finally:
        daemon.stop()


@pytest.mark.asyncio
async def test_two_phase_wave_outside_git_talks_on_the_board_and_attributes_the_diff(wave_daemon, tmp_path):
    root = tmp_path / "plain"
    root.mkdir()
    (root / "README.md").write_text("plain project\n", encoding="utf-8")
    async with wave_daemon.mcp_session() as client:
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
