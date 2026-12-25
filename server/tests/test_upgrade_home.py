"""Upgrade test: the Rust server takes over a home that the Python server wrote.

The Python server creates jobs, a board with posts, claims, and debt, and checkpoints, and then stops. The Rust server
that REFRACT_BIN names starts on the same home. Every record must read the same, and the schema must not change.
Without REFRACT_BIN there is no second server, so the test skips.
"""

from __future__ import annotations

import asyncio
import os
import sqlite3
import time
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon, call_tool_json, wait_for_job
from tests.harness import SCHEMA_VERSION

type Schema = tuple[int, list[tuple[Any, ...]]]

SLUG = "upgrade"
PHASES = [
    {"number": 1, "title": "Store", "files": ["src/a.py"], "depends_on": []},
    {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": [1]},
]


def _snapshot(database: Path) -> tuple[Schema, dict[str, list[str]]]:
    """The schema and every row of every table, as sorted text, of a stopped server."""
    deadline = time.monotonic() + 10
    while True:
        try:
            return _read_database(database)
        except sqlite3.OperationalError:
            # Windows can hold the shared-memory file of a killed daemon for a moment after the process ends.
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.1)


def _read_database(database: Path) -> tuple[Schema, dict[str, list[str]]]:
    with closing(sqlite3.connect(f"{database.resolve().as_uri()}?mode=ro", uri=True)) as connection:
        version = connection.execute("PRAGMA user_version").fetchone()[0]
        objects = connection.execute(
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name"
        ).fetchall()
        rows = {
            name: sorted(repr(row) for row in connection.execute(f'SELECT * FROM "{name}"'))
            for kind, name, _table, _sql in objects
            if kind == "table"
        }
    return (version, objects), rows


async def _submit(client: Any, repo: Path, prompt: str, **extra: Any) -> str:
    submitted = await call_tool_json(
        client, "submit", {"path": str(repo), "prompt": prompt, **extra}
    )
    job_id = submitted["job"]["id"]
    await wait_for_job(client, job_id, timeout_s=60)
    return job_id


async def _seed(daemon: ContractDaemon) -> tuple[list[str], list[str]]:
    """Create the records on the Python server. Return the job IDs and the checkpoint IDs."""
    (daemon.repo / "src").mkdir()
    source = daemon.repo / "src" / "a.py"
    source.write_text("one\n", encoding="utf-8")
    base = {"path": str(daemon.repo), "slug": SLUG}
    async with daemon.mcp_session() as session:

        async def write(op: str, revision: int, data: dict[str, Any]) -> None:
            written = await call_tool_json(
                session,
                "board_write",
                {**base, "op": op, "expected_revision": revision, "data": data},
            )
            assert written["board"]["revision"] == revision + 1, written

        created = await call_tool_json(
            session, "board_write", {**base, "op": "create", "data": {"phases": PHASES}}
        )
        assert created["board"]["revision"] == 1
        await write("claims", 1, {"claims": {"1": ["src/a.py"], "2": ["docs"]}})
        await write(
            "state",
            2,
            {"status": "ACTIVE", "state": {"current_phase": 1, "next_action": "Upgrade é ✓"}},
        )
        await write("debt_add", 3, {"phase": 1, "item": "An open item", "owner": "user"})
        posted = await call_tool_json(
            session,
            "board_post",
            {**base, "kind": "prompt", "body": "Phase 1 request é ✓", "phase": 1},
        )
        assert posted["post"]["id"]

        checkpoints = []
        for label, text in (("base", "one\n"), ("candidate", "two\n")):
            source.write_text(text, encoding="utf-8")
            captured = await call_tool_json(
                session, "checkpoint", {**base, "op": "capture", "phase": 1, "label": label}
            )
            checkpoints.append(captured["checkpoint"]["id"])

        jobs = [
            await _submit(session, daemon.repo, "First job", agent="advise", session="notes"),
            await _submit(session, daemon.repo, "Second job", agent="advise", session="notes"),
            await _submit(session, daemon.repo, "Phase job", agent="worker", session=SLUG, phase=1),
        ]
    return jobs, checkpoints


async def _wait_for_repo_facts(daemon: ContractDaemon) -> None:
    """Both servers fill the repository facts of a job in the background, and send null until then."""
    deadline = time.monotonic() + 30
    while True:
        response = await daemon.async_http_request("GET", "/dashboard/api/jobs")
        assert response.status == 200, (response.status, response.body)
        listed = response.json()["jobs"]
        assert listed
        if all(job["repo_root"] is not None for job in listed):
            return
        assert time.monotonic() < deadline, listed
        await asyncio.sleep(0.05)


async def _read(daemon: ContractDaemon, jobs: list[str], checkpoints: list[str]) -> dict[str, Any]:
    """Read every record through the HTTP and MCP interfaces."""
    await _wait_for_repo_facts(daemon)
    records: dict[str, Any] = {}
    board_id = daemon.query_db("SELECT id FROM boards")[0]["id"]
    paths = ["/dashboard/api/jobs", "/dashboard/api/boards", f"/dashboard/api/boards/{board_id}"]
    paths += [f"/dashboard/api/boards/{board_id}/phases/1/journal"]
    paths += [
        f"/dashboard/api/boards/{board_id}/diff?base={checkpoints[0]}&target={checkpoints[1]}"
    ]
    paths += [f"/dashboard/api/jobs/{job_id}{part}" for job_id in jobs for part in ("", "/output")]
    for path in paths:
        response = await daemon.async_http_request("GET", path)
        assert response.status == 200, (path, response.status, response.body)
        records[path] = response.json()
    base = {"path": str(daemon.repo), "slug": SLUG}
    async with daemon.mcp_session() as session:
        records["board"] = await call_tool_json(session, "board_read", base)
        post_ids = [post["id"] for post in records["board"]["posts"]]
        assert post_ids
        records["posts"] = await call_tool_json(
            session, "board_read", {**base, "post_ids": post_ids}
        )
        records["diff"] = await call_tool_json(
            session,
            "checkpoint",
            {**base, "op": "diff", "phase": 1, "base": checkpoints[0], "target": checkpoints[1]},
        )
        # Each diff writes a new patch file with a random name, so the content stands for the path.
        records["patch"] = Path(records["diff"].pop("patch_path")).read_bytes()
        assert b"+two" in records["patch"]
        for job_id in jobs:
            records[f"wait {job_id}"] = await wait_for_job(session, job_id)
    return records


@pytest.mark.asyncio
async def test_the_rust_server_reads_a_python_home_without_a_schema_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = os.environ.get("REFRACT_BIN")
    if not binary:
        pytest.skip("REFRACT_BIN names no Rust server")
    daemon = ContractDaemon(tmp_path)
    try:
        monkeypatch.delenv("REFRACT_BIN")
        daemon.start()
        jobs, checkpoints = await _seed(daemon)
        expected = await _read(daemon, jobs, checkpoints)
        daemon.stop()
        schema, rows = _snapshot(daemon.db_path)
        assert schema[0] == SCHEMA_VERSION

        monkeypatch.setenv("REFRACT_BIN", binary)
        daemon.start()
        found = await _read(daemon, jobs, checkpoints)
        assert found.keys() == expected.keys()
        for name, record in expected.items():
            assert found[name] == record, (
                name,
                [key for key in record if found[name].get(key) != record[key]],
            )
        source = daemon.repo / "src" / "a.py"
        async with daemon.mcp_session() as session:
            restored = await call_tool_json(
                session,
                "checkpoint",
                {
                    "path": str(daemon.repo),
                    "slug": SLUG,
                    "op": "restore",
                    "phase": 1,
                    "target": checkpoints[0],
                    "expected": checkpoints[1],
                },
            )
            assert source.read_text(encoding="utf-8") == "one\n", restored
        daemon.stop()
        schema_after, after = _snapshot(daemon.db_path)
        assert schema_after == schema
        for table, before in rows.items():
            missing = set(before) - set(after[table])
            assert not missing, (table, missing)

        # The Rust server also runs new work on the home.
        daemon.start()
        async with daemon.mcp_session() as session:
            await _submit(session, daemon.repo, "New job", agent="advise", session="notes")
    finally:
        daemon.stop()
