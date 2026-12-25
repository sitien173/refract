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
@pytest.mark.python_only
async def test_board_read_lists_boards_and_returns_one_board_outside_git(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        assert (await _call(client, "board_read", {"path": str(root)}))["boards"] == []
        created = await _create(client, root)
        listed = await _call(client, "board_read", {"path": str(root)})
        assert [item["id"] for item in listed["boards"]] == [created["id"]]
        assert set(listed["boards"][0]) == {"id", "slug", "status", "revision", "current_phase", "updated_at"}
        read = await _call(client, "board_read", {"path": str(root), "slug": "swarm"})
        assert set(read) == {
        "board", "checkpoints", "workspaces", "stale_pulls", "debt", "posts", "next_after", "truncated", "result_path",
    }
        assert read["debt"] == []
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
@pytest.mark.python_only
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
@pytest.mark.python_only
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
@pytest.mark.python_only
async def test_board_post_accepts_each_kind_and_validates_mentions_and_size(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        ids = []
        for kind in ("prompt", "note", "journal", "review", "message", "decision", "result"):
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
        [header] = later["posts"]
        assert "body" not in header
        full = await _call(client, "board_read", {**base, "post_ids": [header["id"]]})
        assert [post["body"] for post in full["posts"]] == ["token=[REDACTED] for phase two"]


@pytest.mark.asyncio
@pytest.mark.python_only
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
        headers = await _call(client, "board_read", {**base, "limit": 3})
        assert headers["truncated"] is False
        assert [post["size_bytes"] for post in headers["posts"]] == [len(body) for body in bodies]
        read = await _call(client, "board_read", {**base, "post_ids": [1, 2, 3]})
        assert read["truncated"] is True
        assert all("body" not in post for post in read["posts"])
        assert Path(read["result_path"]).suffix == ".json"
        full = json.loads(Path(read["result_path"]).read_text(encoding="utf-8"))
        assert [post["body"] for post in full["posts"]] == bodies


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_post_rejects_the_kinds_that_only_the_server_writes(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        created = await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        for kind in ("question", "answer"):
            rejected = await _call(client, "board_post", {**base, "kind": kind, "body": "x", "phase": 1})
            assert rejected["error"]["code"] == "invalid_request", kind
            assert kind in rejected["error"]["message"]
        assert runtime.database.posts(created["id"]) == []
        accepted = await _call(client, "board_post", {**base, "kind": "result", "body": "inline reply", "phase": 1})
        assert accepted["post"]["kind"] == "result"
        [stored] = runtime.database.posts(created["id"], kind="result")
        assert (stored.author_kind, stored.author_job_id, stored.body) == ("coordinator", None, "inline reply")


HEADER_KEYS = {"id", "phase", "kind", "author_kind", "author_job_id", "mentions", "created_at", "size_bytes", "first_line"}


def _prompt(index: int) -> str:
    return f"# Phase {index} prompt\n" + "\n".join(f"line {line}: " + "x" * 100 for line in range(95))


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_default_board_read_returns_post_headers_that_fit_without_a_spill_file(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        bodies = []
        for index in range(25):
            body = _prompt(index)
            bodies.append(body)
            assert len(body.encode("utf-8")) >= 9 * 1024
            await _call(client, "board_post", {
                **base, "kind": "prompt", "body": body, "phase": 1 + index % 2, "mentions": ["role:coordinator"],
            })
        response = await client.call_tool("board_read", base)
        assert len(response.content[0].text.encode("utf-8")) < 9_000
        read = json.loads(response.content[0].text)
        assert (read["truncated"], read["result_path"]) == (False, None)
        assert not (runtime.database.results_dir.parent / "boards").exists()
        assert len(read["posts"]) == 25
        for index, header in enumerate(read["posts"]):
            assert set(header) == HEADER_KEYS
            assert "body" not in header
            assert header["size_bytes"] == len(bodies[index].encode("utf-8"))
            assert header["first_line"] == f"# Phase {index} prompt"
            assert header["mentions"] == ["role:coordinator"]
            assert (header["author_kind"], header["author_job_id"], header["kind"]) == ("coordinator", None, "prompt")
        assert read["next_after"] == read["posts"][-1]["id"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_post_header_first_line_is_at_most_160_utf8_bytes_on_a_character_boundary(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        for body in ("\n\n  é" + "é" * 199 + "\nsecond", "short\r\nnext", "ab" + "é" * 80):
            await _call(client, "board_post", {**base, "kind": "note", "body": body})
        lines = [post["first_line"] for post in (await _call(client, "board_read", base))["posts"]]
        assert lines == ["é" * 80, "short", "ab" + "é" * 79]
        assert all(len(line.encode("utf-8")) <= 160 for line in lines)


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_read_post_ids_returns_full_bodies_and_rejects_more_than_twenty(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        ids = [
            (await _call(client, "board_post", {**base, "kind": "note", "body": f"body {index}", "phase": 1}))["post"]["id"]
            for index in range(21)
        ]
        picked = await _call(client, "board_read", {**base, "post_ids": [ids[4], ids[1]]})
        assert [post["body"] for post in picked["posts"]] == ["body 1", "body 4"]
        assert HEADER_KEYS | {"body"} == set(picked["posts"][0])
        assert (picked["truncated"], picked["result_path"]) == (False, None)
        twenty = await _call(client, "board_read", {**base, "post_ids": ids[:20]})
        assert len(twenty["posts"]) == 20
        too_many = await _call(client, "board_read", {**base, "post_ids": ids})
        assert too_many["error"]["code"] == "invalid_request"
        assert "20" in too_many["error"]["message"]
        assert too_many["error"]["next_action"]
        unknown = await _call(client, "board_read", {**base, "post_ids": [ids[0], 9999]})
        assert unknown["error"]["code"] == "invalid_request"
        assert "9999" in unknown["error"]["message"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_debt_add_and_debt_remove_change_rows_and_the_revision(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        created = await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        added = await _call(client, "board_write", {
            **base, "op": "debt_add", "expected_revision": 1, "data": {"phase": 2, "item": "Cover the retry path", "owner": "Phase 3"},
        })
        assert added["board"]["revision"] == 2
        read = await _call(client, "board_read", base)
        [row] = read["debt"]
        assert {key: row[key] for key in ("phase", "item", "owner")} == {"phase": 2, "item": "Cover the retry path", "owner": "Phase 3"}
        assert set(row) == {"id", "phase", "item", "owner", "created_at"}
        assert [item.item for item in runtime.database.debt(created["id"])] == ["Cover the retry path"]
        only_one = await _call(client, "board_read", {**base, "phase": 1})
        assert only_one["debt"] == []
        stale = await _call(client, "board_write", {
            **base, "op": "debt_add", "expected_revision": 1, "data": {"phase": 1, "item": "x", "owner": "y"},
        })
        assert stale["error"]["code"] == "invalid_state"
        for data in (
            {"phase": 9, "item": "x", "owner": "y"},
            {"phase": 1, "item": " ", "owner": "y"},
            {"phase": 1, "item": "x"},
            {"item": "x", "owner": "y"},
            {"phase": 1, "item": "x", "owner": "y", "extra": 1},
        ):
            rejected = await _call(client, "board_write", {**base, "op": "debt_add", "expected_revision": 2, "data": data})
            assert rejected["error"]["code"] == "invalid_request", data
        removed = await _call(client, "board_write", {
            **base, "op": "debt_remove", "expected_revision": 2, "data": {"id": row["id"]},
        })
        assert removed["board"]["revision"] == 3
        assert (await _call(client, "board_read", base))["debt"] == []
        for data in ({"id": row["id"]}, {}, {"id": "1"}, {"id": 1, "phase": 1}):
            rejected = await _call(client, "board_write", {**base, "op": "debt_remove", "expected_revision": 3, "data": data})
            assert rejected["error"]["code"] == "invalid_request", data
        assert (await _call(client, "board_read", base))["board"]["revision"] == 3


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_phase_op_sets_summary_and_both_review_statuses(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        done = await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": 1,
            "data": {"number": 1, "status": "done", "summary": "Store landed", "spec_status": "PASS", "quality_status": "PASS_WITH_DEBT"},
        })
        assert done["board"]["revision"] == 2
        [first, second] = (await _call(client, "board_read", base))["board"]["phases"]
        assert (first["status"], first["summary"], first["spec_status"], first["quality_status"]) == (
            "done", "Store landed", "PASS", "PASS_WITH_DEBT",
        )
        assert (second["summary"], second["spec_status"], second["quality_status"]) == (None, None, None)
        cleared = await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": 2, "data": {"number": 1, "quality_status": None},
        })
        assert cleared["board"]["revision"] == 3
        for data in ({"number": 1, "spec_status": "OK"}, {"number": 1, "quality_status": "pass"}, {"number": 1, "summary": 5}):
            rejected = await _call(client, "board_write", {**base, "op": "phase", "expected_revision": 3, "data": data})
            assert rejected["error"]["code"] == "invalid_request", data


@pytest.mark.asyncio
@pytest.mark.parametrize("key", ["debt", "completed_phases"])
@pytest.mark.parametrize("nested", [True, False])
@pytest.mark.python_only
async def test_state_op_rejects_debt_and_completed_phases(tmp_path, monkeypatch, key, nested):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        created = await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        data = {"state": {"current_phase": 1, key: []}} if nested else {key: []}
        rejected = await _call(client, "board_write", {**base, "op": "state", "expected_revision": 1, "data": data})
        assert rejected["error"]["code"] == "invalid_request"
        assert key in rejected["error"]["message"]
        assert "debt_add" in rejected["error"]["next_action"]
        assert "op=phase" in rejected["error"]["next_action"]
        board_row = runtime.database.board_by_id(created["id"])
        assert (board_row.revision, board_row.state) == (1, {})
        accepted = await _call(client, "board_write", {
            **base, "op": "state", "expected_revision": 1, "data": {"state": {"current_phase": 1}},
        })
        assert accepted["board"]["revision"] == 2


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_board_read_journal_view_needs_a_phase_and_returns_the_phase_journal(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        created = await _create(client, root)
        base = {"path": str(root), "slug": "swarm"}
        await _call(client, "board_write", {
            **base, "op": "phase", "expected_revision": 1,
            "data": {"number": 1, "status": "done", "summary": "Store landed", "spec_status": "PASS"},
        })
        await _call(client, "board_post", {**base, "kind": "prompt", "body": "# Phase 1\nDo it.", "phase": 1})
        await _call(client, "board_post", {**base, "kind": "note", "body": "other phase", "phase": 2})
        runtime.database.open_host_job(
            job_id="job-host", project_id=runtime.resolve_project(str(root)).id, agent="worker", session="s", prompt="x",
            plan_json="{}", board_id=created["id"], phase=1, model="sonnet",
        )
        missing = await _call(client, "board_read", {**base, "view": "journal"})
        assert missing["error"]["code"] == "invalid_request"
        assert "phase" in missing["error"]["message"]
        assert missing["error"]["next_action"]
        unknown = await _call(client, "board_read", {**base, "view": "journal", "phase": 9})
        assert unknown["error"]["code"] == "invalid_request"
        both = await _call(client, "board_read", {**base, "view": "journal", "phase": 1, "post_ids": [1]})
        assert both["error"]["code"] == "invalid_request"
        journal = await _call(client, "board_read", {**base, "view": "journal", "phase": 1})
        assert set(journal) == {"phase", "jobs", "posts", "truncated", "result_path"}
        assert (journal["truncated"], journal["result_path"]) == (False, None)
        assert (journal["phase"]["status"], journal["phase"]["summary"], journal["phase"]["spec_status"]) == ("done", "Store landed", "PASS")
        assert journal["phase"]["quality_status"] is None
        assert [(job["id"], job["state"], job["target"], job["model"]) for job in journal["jobs"]] == [
            ("job-host", "running", "host", "sonnet"),
        ]
        assert [(post["kind"], post["first_line"]) for post in journal["posts"]] == [("prompt", "# Phase 1")]
        assert all("body" not in post for post in journal["posts"])
        stored = runtime.database.phase_journal(created["id"], 1)
        assert {key: journal[key] for key in ("phase", "jobs", "posts")} == stored


# ---- black-box tests: the daemon of tests/contract/conftest.py runs as a subprocess (Python or REFRACT_BIN) ----------

async def _bb_board_create(session, root: Path, slug: str = "swarm") -> dict:
    created = await _call(session, "board_write", {"path": str(root), "slug": slug, "op": "create", "data": {"phases": PHASES}})
    assert created["board"]["revision"] == 1
    return created["board"]


@pytest.mark.asyncio
async def test_blackbox_board_read_lists_boards_and_rejects_a_duplicate_or_missing_board(daemon, tmp_path):
    root = _plain(tmp_path)
    async with daemon.mcp_session() as session:
        assert (await _call(session, "board_read", {"path": str(root)}))["boards"] == []
        created = await _bb_board_create(session, root)
        listed = await _call(session, "board_read", {"path": str(root)})
        assert [item["id"] for item in listed["boards"]] == [created["id"]]
        assert set(listed["boards"][0]) == {"id", "slug", "status", "revision", "current_phase", "updated_at"}
        read = await _call(session, "board_read", {"path": str(root), "slug": "swarm"})
        assert set(read) == {
            "board", "checkpoints", "workspaces", "stale_pulls", "debt", "posts", "next_after", "truncated", "result_path",
        }
        assert read["board"]["status"] == "ACTIVE"
        assert [item["number"] for item in read["board"]["phases"]] == [1, 2]
        assert read["board"]["phases"][1]["depends_on"] == [1]
        assert (read["debt"], read["posts"], read["workspaces"], read["stale_pulls"]) == ([], [], [], [])
        assert (read["next_after"], read["truncated"], read["result_path"]) == (0, False, None)
        duplicate = await _call(session, "board_write", {"path": str(root), "slug": "swarm", "op": "create", "data": {"phases": PHASES}})
        assert duplicate["error"]["code"] == "invalid_state"
        missing = await _call(session, "board_read", {"path": str(root), "slug": "other"})
        assert missing["error"]["code"] == "invalid_request"
        assert "board_write" in missing["error"]["next_action"]
        unknown_phase = await _call(session, "board_read", {"path": str(root), "slug": "swarm", "phase": 9})
        assert unknown_phase["error"]["code"] == "invalid_request"


@pytest.mark.asyncio
async def test_blackbox_board_write_bumps_the_revision_and_rejects_a_stale_one(daemon, tmp_path):
    root = _plain(tmp_path)
    async with daemon.mcp_session() as session:
        await _bb_board_create(session, root)
        base = {"path": str(root), "slug": "swarm"}
        state = await _call(session, "board_write", {
            **base, "op": "state", "expected_revision": 1, "data": {"status": "BLOCKED", "state": {"current_phase": 1}},
        })
        assert (state["board"]["revision"], state["board"]["status"], state["board"]["current_phase"]) == (2, "BLOCKED", 1)
        stale = await _call(session, "board_write", {**base, "op": "state", "expected_revision": 1, "data": {"status": "ACTIVE"}})
        assert stale["error"]["code"] == "invalid_state"
        assert "board_read" in stale["error"]["next_action"]
        phase = await _call(session, "board_write", {
            **base, "op": "phase", "expected_revision": 2, "data": {"number": 1, "status": "implementing"},
        })
        assert phase["board"]["revision"] == 3
        claims = await _call(session, "board_write", {
            **base, "op": "claims", "expected_revision": 3, "data": {"claims": {"1": ["src/store.py"], "2": ["src/tools/"]}},
        })
        assert claims["board"]["revision"] == 4
        conflict = await _call(session, "board_write", {
            **base, "op": "claims", "expected_revision": 4, "data": {"claims": {"2": ["src/store.py"]}},
        })
        assert conflict["error"]["code"] == "invalid_request"
        assert "src/store.py" in conflict["error"]["message"] and "phase 1" in conflict["error"]["message"]
        released = await _call(session, "board_write", {**base, "op": "release", "expected_revision": 4, "data": {"phase": 1}})
        assert released["board"]["revision"] == 5
        read = await _call(session, "board_read", base)
        assert read["board"]["claims"] == {"2": ["src/tools"]}
        debt = await _call(session, "board_write", {
            **base, "op": "debt_add", "expected_revision": 5, "data": {"phase": 2, "item": "tidy", "owner": "later"},
        })
        assert debt["board"]["revision"] == 6
        assert [item["item"] for item in (await _call(session, "board_read", base))["debt"]] == ["tidy"]


@pytest.mark.asyncio
async def test_blackbox_board_post_appends_posts_and_refuses_the_server_kinds(daemon, tmp_path):
    root = _plain(tmp_path)
    async with daemon.mcp_session() as session:
        await _bb_board_create(session, root)
        base = {"path": str(root), "slug": "swarm"}
        posted = await _call(session, "board_post", {
            **base, "kind": "note", "body": "first note", "phase": 1, "mentions": ["phase:2"],
        })
        post_id = posted["post"]["id"]
        headers = (await _call(session, "board_read", base))["posts"]
        assert [item["id"] for item in headers] == [post_id]
        assert headers[0]["first_line"] == "first note"
        assert "body" not in headers[0]
        full = await _call(session, "board_read", {**base, "post_ids": [post_id]})
        assert full["posts"][0]["body"] == "first note"
        question = await _call(session, "board_post", {**base, "kind": "question", "body": "why"})
        assert question["error"]["code"] == "invalid_request"
        assert question["error"]["message"] == "The server writes question posts."
        handoff = await _call(session, "board_post", {**base, "kind": "handoff", "body": "x"})
        assert handoff["error"]["code"] == "invalid_request"  # handoff is not in the kind enum of the tool schema
        too_big = await _call(session, "board_post", {**base, "kind": "note", "body": "x" * 65537})
        assert too_big["error"]["code"] == "invalid_request"
        after = await _call(session, "board_read", {**base, "after": post_id})
        assert after["posts"] == []
