"""Contract tests for the checkpoint tool: capture, diff with claim attribution, and restore."""

from __future__ import annotations

import asyncio
import json
import os
import stat
from pathlib import Path

import pytest

from refract.api.mcp import board
from refract.api.mcp.responses import MAX_RESPONSE_BYTES
from refract.checkpoints import CheckpointPolicy
from tests.orchestration_helpers import BlockingDrivers, repository
from tests.test_server import _connected_client

PHASES = [
    {"number": 1, "title": "Code", "files": ["src/a.py"], "depends_on": []},
    {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": []},
]


async def _call(client, name: str, arguments: dict) -> dict:
    response = await client.call_tool(name, arguments)
    text = response.content[0].text
    assert len(text.encode("utf-8")) < MAX_RESPONSE_BYTES
    payload = json.loads(text)
    return {"error": payload} if response.is_error else payload


def _plain(tmp_path: Path) -> Path:
    root = tmp_path / "plain"
    (root / "src").mkdir(parents=True)
    (root / "src" / "a.py").write_text("one\n", encoding="utf-8")
    (root / ".env").write_text("TOKEN=secret\n", encoding="utf-8")
    return root


async def _board(client, root: Path) -> dict:
    base = {"path": str(root), "slug": "wave"}
    await _call(client, "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
    claims = await _call(client, "board_write", {
        **base, "op": "claims", "expected_revision": 1, "data": {"claims": {"1": ["src/a.py"], "2": ["docs"]}},
    })
    assert claims["board"]["revision"] == 2
    return base


async def _capture(client, base: dict, label: str, phase: int | None = None) -> dict:
    arguments = {**base, "op": "capture", "label": label}
    if phase is not None:
        arguments["phase"] = phase
    captured = await _call(client, "checkpoint", arguments)
    return captured["checkpoint"]


@pytest.mark.asyncio
@pytest.mark.parametrize("git", [True, False])
@pytest.mark.python_only
async def test_capture_stores_a_checkpoint_row_in_git_and_plain_directories(tmp_path, monkeypatch, git):
    root = repository(tmp_path) if git else _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, root)
        captured = await _capture(client, base, "base", phase=1)
        assert set(captured) == {"id", "label", "phase", "files", "bytes", "excluded"}
        assert captured["label"] == "base"
        assert captured["phase"] == 1
        assert captured["files"] == 1
        assert captured["excluded"] == (0 if git else 1)
        store = runtime.database.results_dir.parent / "checkpoints"
        assert any(store.iterdir())
        read = await _call(client, "board_read", base)
        assert [item["id"] for item in read["checkpoints"]] == [captured["id"]]
        unlabeled = await _call(client, "checkpoint", {**base, "op": "capture"})
        assert unlabeled["error"]["code"] == "invalid_request"
        unknown_phase = await _call(client, "checkpoint", {**base, "op": "capture", "label": "x", "phase": 9})
        assert unknown_phase["error"]["code"] == "invalid_request"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_capture_above_max_bytes_returns_checkpoint_too_large(tmp_path, monkeypatch):
    root = _plain(tmp_path)

    async def small(_runtime, _root):
        return CheckpointPolicy(max_bytes=2, max_file_bytes=2, exclude=())

    monkeypatch.setattr(board, "_policy", small)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, root)
        too_large = await _call(client, "checkpoint", {**base, "op": "capture", "label": "base"})
        assert too_large["error"]["code"] == "checkpoint_too_large"
        assert "src/" in too_large["error"]["message"]
        assert "[checkpoint] exclude" in too_large["error"]["next_action"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_diff_assigns_each_changed_path_to_its_claim_phase(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, root)
        start = await _capture(client, base, "wave-base")
        (root / "src" / "a.py").write_text("two\n", encoding="utf-8")
        (root / "docs").mkdir()
        (root / "docs" / "b.md").write_text("doc\n", encoding="utf-8")
        (root / "other.txt").write_text("stray\n", encoding="utf-8")
        (root / ".env").write_text("TOKEN=changed\n", encoding="utf-8")
        end = await _capture(client, base, "wave-end")
        diffed = await _call(client, "checkpoint", {**base, "op": "diff", "base": start["id"], "target": end["id"]})
        assert diffed["changed"] == [
            {"path": "docs/b.md", "status": "added", "binary": False, "phase": 2},
            {"path": "other.txt", "status": "added", "binary": False, "phase": None},
            {"path": "src/a.py", "status": "modified", "binary": False, "phase": 1},
        ]
        assert diffed["unclaimed"] == ["other.txt"]
        assert "exclude" in diffed["note"]
        patch = Path(diffed["patch_path"])
        assert patch.parent.name == "diffs"
        text = patch.read_text(encoding="utf-8")
        assert "+++ b/docs/b.md" in text
        assert "-one" in text and "+two" in text
        assert ".env" not in text
        if os.name != "nt":
            assert stat.S_IMODE(patch.stat().st_mode) == 0o600
        limited = await _call(client, "checkpoint", {
            **base, "op": "diff", "base": start["id"], "target": end["id"], "paths": ["docs"],
        })
        assert [item["path"] for item in limited["changed"]] == ["docs/b.md"]
        unknown = await _call(client, "checkpoint", {**base, "op": "diff", "base": "missing", "target": end["id"]})
        assert unknown["error"]["code"] == "invalid_request"


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_diff_patch_exclude_hides_text_but_not_the_path_or_its_claim(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    (root / ".refract").mkdir()
    (root / ".refract" / "config.toml").write_text('[checkpoint]\npatch_exclude = ["gen/"]\n', encoding="utf-8")
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, root)
        start = await _capture(client, base, "wave-base")
        (root / "src" / "a.py").write_text("two\n", encoding="utf-8")
        (root / "docs" / "gen").mkdir(parents=True)
        (root / "docs" / "gen" / "out.js").write_text("generated claimed\n", encoding="utf-8")
        (root / "gen").mkdir()
        (root / "gen" / "other.js").write_text("generated stray\n", encoding="utf-8")
        end = await _capture(client, base, "wave-end")
        diffed = await _call(client, "checkpoint", {**base, "op": "diff", "base": start["id"], "target": end["id"]})
        assert diffed["changed"] == [
            {"path": "docs/gen/out.js", "status": "added", "binary": False, "phase": 2, "patch_excluded": True},
            {"path": "gen/other.js", "status": "added", "binary": False, "phase": None, "patch_excluded": True},
            {"path": "src/a.py", "status": "modified", "binary": False, "phase": 1},
        ]
        assert diffed["unclaimed"] == ["gen/other.js"]
        assert "2 changed paths match [checkpoint] patch_exclude" in diffed["note"]
        text = Path(diffed["patch_path"]).read_text(encoding="utf-8")
        assert "Generated file a/docs/gen/out.js and b/docs/gen/out.js differ\n" in text
        assert "Generated file a/gen/other.js and b/gen/other.js differ\n" in text
        assert "generated" not in text
        assert "-one" in text and "+two" in text


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_diff_without_patch_exclude_reports_zero_and_keeps_the_text(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, root)
        start = await _capture(client, base, "wave-base")
        (root / "gen").mkdir()
        (root / "gen" / "other.js").write_text("generated stray\n", encoding="utf-8")
        end = await _capture(client, base, "wave-end")
        diffed = await _call(client, "checkpoint", {**base, "op": "diff", "base": start["id"], "target": end["id"]})
        assert "patch_excluded" not in diffed["changed"][0]
        assert "0 changed paths match [checkpoint] patch_exclude" in diffed["note"]
        assert "+generated stray" in Path(diffed["patch_path"]).read_text(encoding="utf-8")


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_restore_is_refused_while_a_project_job_is_active(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        base = await _board(client, root)
        start = await _capture(client, base, "base")
        (root / "README.md").write_text("changed\n", encoding="utf-8")
        end = await _capture(client, base, "candidate")
        runtime.drivers = BlockingDrivers()
        job = (await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "block"}))["job"]
        await asyncio.wait_for(runtime.drivers.started.wait(), timeout=10)
        refused = await _call(client, "checkpoint", {**base, "op": "restore", "target": start["id"], "expected": end["id"]})
        assert refused["error"]["code"] == "invalid_state"
        assert (root / "README.md").read_text(encoding="utf-8") == "changed\n"
        await _call(client, "cancel", {"job_id": job["id"]})
        await _call(client, "wait", {"job_ids": [job["id"]], "timeout_s": 10})


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_submit_is_refused_while_a_restore_runs(tmp_path, monkeypatch):
    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        project = runtime.resolve_project(str(root))
        runtime._restoring.add(project.id)
        refused = await _call(client, "submit", {"path": str(root), "agent": "advise", "prompt": "x"})
        assert refused["error"]["code"] == "invalid_state"
        assert "restore" in refused["error"]["message"]


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_restore_refuses_a_conflict_then_restores_and_records_pre_restore(tmp_path, monkeypatch):
    root = _plain(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, _runtime):
        base = await _board(client, root)
        start = await _capture(client, base, "base", phase=1)
        (root / "src" / "a.py").write_text("two\n", encoding="utf-8")
        (root / "src" / "new.py").write_text("new\n", encoding="utf-8")
        end = await _capture(client, base, "candidate", phase=1)
        conflict = await _call(client, "checkpoint", {**base, "op": "restore", "target": end["id"], "expected": start["id"]})
        assert conflict["error"]["code"] == "invalid_state"
        assert "src/a.py" in conflict["error"]["message"]
        restored = await _call(client, "checkpoint", {
            **base, "op": "restore", "phase": 1, "target": start["id"], "expected": end["id"], "paths": ["src"],
        })
        assert restored["written"] == ["src/a.py", "src/new.py"]
        assert (root / "src" / "a.py").read_text(encoding="utf-8") == "one\n"
        assert not (root / "src" / "new.py").exists()
        assert (root / ".env").read_text(encoding="utf-8") == "TOKEN=secret\n"
        read = await _call(client, "board_read", base)
        labels = {item["id"]: item["label"] for item in read["checkpoints"]}
        assert labels[restored["pre_restore"]] == "pre-restore"


# ---- black-box tests: the daemon of tests/contract/conftest.py runs as a subprocess (Python or REFRACT_BIN) ----------

async def _bb_board(session, root: Path) -> dict:
    base = {"path": str(root), "slug": "wave"}
    await _call(session, "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
    claims = await _call(session, "board_write", {
        **base, "op": "claims", "expected_revision": 1, "data": {"claims": {"1": ["src/a.py"], "2": ["docs"]}},
    })
    assert claims["board"]["revision"] == 2
    return base


@pytest.mark.asyncio
async def test_blackbox_capture_diff_and_restore_a_plain_directory(daemon, tmp_path):
    root = _plain(tmp_path)
    async with daemon.mcp_session() as session:
        base = await _bb_board(session, root)
        start = (await _call(session, "checkpoint", {**base, "op": "capture", "label": "base", "phase": 1}))["checkpoint"]
        assert set(start) == {"id", "label", "phase", "files", "bytes", "excluded"}
        assert (start["label"], start["phase"], start["files"], start["excluded"]) == ("base", 1, 1, 1)
        assert any((daemon.home / "checkpoints").iterdir())
        (root / "src" / "a.py").write_text("two\n", encoding="utf-8")
        (root / "docs").mkdir()
        (root / "docs" / "b.md").write_text("doc\n", encoding="utf-8")
        (root / "other.txt").write_text("stray\n", encoding="utf-8")
        (root / ".env").write_text("TOKEN=changed\n", encoding="utf-8")
        end = (await _call(session, "checkpoint", {**base, "op": "capture", "label": "end"}))["checkpoint"]
        diffed = await _call(session, "checkpoint", {**base, "op": "diff", "base": start["id"], "target": end["id"]})
        assert diffed["changed"] == [
            {"path": "docs/b.md", "status": "added", "binary": False, "phase": 2},
            {"path": "other.txt", "status": "added", "binary": False, "phase": None},
            {"path": "src/a.py", "status": "modified", "binary": False, "phase": 1},
        ]
        assert diffed["unclaimed"] == ["other.txt"]
        patch = Path(diffed["patch_path"])
        assert patch.parent.name == "diffs"
        text = patch.read_text(encoding="utf-8")
        assert "+++ b/docs/b.md" in text and "-one" in text and "+two" in text and ".env" not in text
        limited = await _call(session, "checkpoint", {
            **base, "op": "diff", "base": start["id"], "target": end["id"], "paths": ["docs"],
        })
        assert [item["path"] for item in limited["changed"]] == ["docs/b.md"]
        unknown = await _call(session, "checkpoint", {**base, "op": "diff", "base": "missing", "target": end["id"]})
        assert unknown["error"]["code"] == "invalid_request"
        restored = await _call(session, "checkpoint", {
            **base, "op": "restore", "target": start["id"], "expected": end["id"],
        })
        assert set(restored) == {"pre_restore", "written", "truncated", "result_path"}
        assert (root / "src" / "a.py").read_text(encoding="utf-8") == "one\n"
        assert not (root / "other.txt").exists()
        assert (root / ".env").read_text(encoding="utf-8") == "TOKEN=changed\n"
        read = await _call(session, "board_read", base)
        assert [item["label"] for item in read["checkpoints"]] == ["base", "end", "pre-restore"]


@pytest.mark.asyncio
async def test_blackbox_the_checkpoint_tool_validates_phase_source_and_pull_arguments(daemon, tmp_path):
    root = _plain(tmp_path)
    async with daemon.mcp_session() as session:
        base = await _bb_board(session, root)
        unlabeled = await _call(session, "checkpoint", {**base, "op": "capture"})
        assert unlabeled["error"]["code"] == "invalid_request"
        assert unlabeled["error"]["message"] == "op=capture needs a label."
        unknown_phase = await _call(session, "checkpoint", {**base, "op": "capture", "label": "x", "phase": 9})
        assert unknown_phase["error"]["code"] == "invalid_request"
        assert unknown_phase["error"]["message"] == "Phase 9 does not exist on board 'wave'."
        no_phase = await _call(session, "checkpoint", {**base, "op": "capture", "label": "x", "source": "workspace"})
        assert no_phase["error"]["message"] == "source=workspace needs phase."
        wrong_op = await _call(session, "checkpoint", {**base, "op": "diff", "source": "workspace"})
        assert wrong_op["error"]["message"] == "source=workspace applies only to op=capture."
        pull = await _call(session, "checkpoint", {**base, "op": "pull", "phase": 2})
        assert pull["error"]["message"] == "op=pull needs phase and from_phase."
        absent = await _call(session, "checkpoint", {**base, "op": "capture", "label": "x", "phase": 1, "source": "workspace"})
        assert absent["error"]["code"] == "invalid_state"  # phase 1 has no workspace
        missing_board = await _call(session, "checkpoint", {"path": str(root), "slug": "none", "op": "capture", "label": "x"})
        assert missing_board["error"]["code"] == "invalid_request"
