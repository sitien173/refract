"""Contract tests for the Coordinator board tools: board_read, board_write, and board_post."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from refract.api.mcp import board
from refract.api.mcp.responses import MAX_RESPONSE_BYTES
from tests.test_server import _connected_client

PHASES = [
    {"number": 1, "title": "Store", "files": ["src/store.py"], "depends_on": []},
    {"number": 2, "title": "Tools", "files": ["src/tools/"], "depends_on": [1]},
]


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    text = response.content[0].text
    assert len(text.encode("utf-8")) < MAX_RESPONSE_BYTES
    payload = json.loads(text)
    return {"error": payload} if response.is_error else payload


def _plain(tmp_path: Path) -> Path:
    root = tmp_path / "plain"
    root.mkdir()
    return root


async def _create(client, root: Path, slug: str = "swarm") -> dict:
    created = await _call(client, "board_write", {"path": str(root), "slug": slug, "op": "create", "data": {"phases": PHASES}})
    assert created["board"]["revision"] == 1
    return created["board"]


@pytest.mark.asyncio
async def test_board_read_lists_boards_and_returns_one_board_outside_git(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        assert (await _call(client, "board_read", {"path": str(root)}))["boards"] == []
        created = await _create(client, root)
        listed = await _call(client, "board_read", {"path": str(root)})
        assert [item["id"] for item in listed["boards"]] == [created["id"]]
        assert set(listed["boards"][0]) == {"id", "slug", "status", "revision", "current_phase", "updated_at"}
        read = await _call(client, "board_read", {"path": str(root), "slug": "swarm"})
        assert set(read) == {"board", "checkpoints", "posts", "next_after", "truncated", "result_path"}
        assert read["board"]["status"] == "ACTIVE"
        assert [item["number"] for item in read["board"]["phases"]] == [1, 2]
        assert read["board"]["phases"][1]["depends_on"] == [1]
        assert read["board"]["claims"] == {}
        assert read["posts"] == []
        assert read["next_after"] == 0
        assert read["truncated"] is False
        assert read["result_path"] is None
        duplicate = await _call(client, "board_write", {"path": str(root), "slug": "swarm", "op": "create", "data": {"phases": PHASES}})
        assert duplicate["error"]["code"] == "invalid_state"
        missing = await _call(client, "board_read", {"path": str(root), "slug": "other"})
        assert missing["error"]["code"] == "invalid_request"
        assert "board_write" in missing["error"]["next_action"]
        unknown_phase = await _call(client, "board_read", {"path": str(root), "slug": "swarm", "phase": 9})
        assert unknown_phase["error"]["code"] == "invalid_request"


@pytest.mark.asyncio
async def test_board_write_ops_bump_the_revision_and_reject_a_stale_revision(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        state = await _call(client, "board_write", {
            **base, "op": "state", "expected_revision": 1, "data": {"status": "BLOCKED", "state": {"current_phase": 1}},
        })
        assert state["board"]["revision"] == 2
        assert state["board"]["status"] == "BLOCKED"
        assert state["board"]["current_phase"] == 1
        stale = await _call(client, "board_write", {**base, "op": "state", "expected_revision": 1, "data": {"status": "ACTIVE"}})
        assert stale["error"]["code"] == "invalid_state"
        assert "board_read" in stale["error"]["next_action"]
        phase = await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": 2, "data": {"number": 1, "status": "implementing"},
        })
        assert phase["board"]["revision"] == 3
        claims = await _call(client, "board_write", {
            **base, "op": "claims", "expected_revision": 3, "data": {"claims": {"1": ["src/store.py"], "2": ["src/tools/"]}},
        })
        assert claims["board"]["revision"] == 4
        conflict = await _call(client, "board_write", {
            **base, "op": "claims", "expected_revision": 4, "data": {"claims": {"2": ["src/store.py"]}},
        })
        assert conflict["error"]["code"] == "invalid_request"
        assert "src/store.py" in conflict["error"]["message"]
        assert "phase 1" in conflict["error"]["message"]
        released = await _call(client, "board_write", {**base, "op": "release", "expected_revision": 4, "data": {"phase": 1}})
        assert released["board"]["revision"] == 5
        read = await _call(client, "board_read", base)
        assert read["board"]["claims"] == {"2": ["src/tools"]}
        assert read["board"]["phases"][0]["status"] == "implementing"
        assert read["board"]["state"] == {"current_phase": 1}
        for op, data in (
            ("state", {"owner": "x"}),
            ("claims", {"claims": {"one": ["a"]}}),
            ("release", {"phase": 0}),
            ("phase", {"number": 1, "author": "x"}),
            ("create", {"phases": "none"}),
        ):
            rejected = await _call(client, "board_write", {**base, "op": op, "expected_revision": 5, "data": data})
            assert rejected["error"]["code"] in {"invalid_request", "invalid_state"}, op


@pytest.mark.asyncio
@pytest.mark.parametrize("casefold", [True, False])
async def test_board_claims_compare_case_by_platform(tmp_path, monkeypatch, casefold):
    root = _plain(tmp_path)
    monkeypatch.setattr(board, "CASEFOLD_CLAIMS", casefold)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        result = await _call(client, "board_write", {
            "path": str(root), "slug": "swarm", "op": "claims", "expected_revision": 1,
            "data": {"claims": {"1": ["Src/Store.py"], "2": ["src/store.py"]}},
        })
        if casefold:
            assert result["error"]["code"] == "invalid_request"
        else:
            assert result["board"]["revision"] == 2


@pytest.mark.asyncio
async def test_board_post_accepts_each_kind_and_validates_mentions_and_size(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        ids = []
        for kind in ("prompt", "note", "journal", "review", "message", "decision"):
            posted = await _call(client, "board_post", {**base, "kind": kind, "body": f"{kind} body", "phase": 1})
            assert posted["post"]["kind"] == kind
            ids.append(posted["post"]["id"])
        mentioned = await _call(client, "board_post", {
            **base, "kind": "message", "body": "token=hunter2 for phase two", "mentions": ["role:review", "phase:2", "all"],
        })
        assert mentioned["post"]["mentions"] == ["all", "phase:2", "role:review"]
        assert mentioned["post"]["phase"] is None
        for mentions in (["phase:9"], ["bogus"]):
            rejected = await _call(client, "board_post", {**base, "kind": "note", "body": "x", "mentions": mentions})
            assert rejected["error"]["code"] == "invalid_request"
        bad_kind = await _call(client, "board_post", {**base, "kind": "status", "body": "x"})
        assert "error" in bad_kind
        too_large = await _call(client, "board_post", {**base, "kind": "note", "body": "é" * (32 * 1024 + 1)})
        assert too_large["error"]["code"] == "invalid_request"
        assert "65536" in too_large["error"]["message"]
        read = await _call(client, "board_read", {**base, "phase": 1})
        assert [post["id"] for post in read["posts"]] == ids
        assert {post["author_kind"] for post in read["posts"]} == {"coordinator"}
        assert {post["author_job_id"] for post in read["posts"]} == {None}
        assert read["next_after"] == ids[-1]
        later = await _call(client, "board_read", {**base, "after": ids[-1]})
        assert [post["body"] for post in later["posts"]] == ["token=[REDACTED] for phase two"]


@pytest.mark.asyncio
async def test_board_read_moves_a_large_page_to_result_path(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        bodies = [f"{index}" + "x" * (20 * 1024) for index in range(3)]
        for body in bodies:
            await _call(client, "board_post", {**base, "kind": "journal", "body": body, "phase": 2})
        exact = await _call(client, "board_post", {**base, "kind": "note", "body": "y" * board.MAX_POST_BYTES})
        assert "post" in exact
        read = await _call(client, "board_read", {**base, "limit": 3})
        assert read["truncated"] is True
        assert all("body" not in post for post in read["posts"])
        assert read["next_after"] == 3
        full = json.loads(Path(read["result_path"]).read_text(encoding="utf-8"))
        assert [post["body"] for post in full["posts"]] == bodies
        assert full["board"]["id"] == read["board"]["id"]
