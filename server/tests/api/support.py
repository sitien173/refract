"""Helpers of the API tests: board seeding, host jobs, worker posts, and a daemon with its own configuration."""

from __future__ import annotations

import json
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

from tests.contract.conftest import ContractDaemon

BB_PHASES = [
    {"number": 1, "title": "One", "files": ["a.txt"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["b.txt"], "depends_on": []},
]


@contextmanager
def configured_daemon(
    tmp_path: Path, *replacements: tuple[str, str], workers: bool = True
) -> Iterator[ContractDaemon]:
    """Run a daemon whose config.toml has each old text replaced by the new one."""
    instance = ContractDaemon(tmp_path, workers=workers)
    text = instance.config_path.read_text(encoding="utf-8")
    for old, new in replacements:
        assert old in text, old
        text = text.replace(old, new, 1)
    instance.config_path.write_text(text, encoding="utf-8")
    try:
        instance.start()
        yield instance
    finally:
        instance.stop()


def bb_project(tmp_path: Path) -> Path:
    """A plain project directory with the file of phase 1."""
    root = tmp_path / "project"
    root.mkdir()
    (root / "a.txt").write_text("one\n", encoding="utf-8")
    return root


def bb_browser_headers(daemon: ContractDaemon) -> dict[str, str]:
    """The headers of a dashboard page POST: the same origin and the dashboard header."""
    return {
        "Origin": f"http://127.0.0.1:{daemon.port}",
        "X-Refract-Dashboard": "1",
        "Content-Type": "application/json",
    }


async def bb_call(session: Any, name: str, arguments: dict[str, Any], *, error: bool = False) -> dict[str, Any]:
    """Call an MCP tool of the daemon and parse its JSON. A tool error fails the test unless error is True."""
    response = await session.call_tool(name, arguments)
    payload = json.loads(response.content[0].text)
    assert bool(response.is_error) is error, payload
    return payload


async def bb_seed_board(session: Any, root: Path, slug: str = "wave") -> dict[str, Any]:
    """Create a board with two phases, claims, state, a prompt and a note, and two checkpoints around an edit."""
    base = {"path": str(root), "slug": slug}
    created = await bb_call(session, "board_write", {**base, "op": "create", "data": {"phases": BB_PHASES}})
    await bb_call(session, "board_write", {
        **base, "op": "state", "expected_revision": 1,
        "data": {"state": {"current_phase": 1, "next_action": "Execute Phase 1"}},
    })
    await bb_call(session, "board_write", {
        **base, "op": "claims", "expected_revision": 2, "data": {"claims": {"1": ["a.txt"]}},
    })
    first = (await bb_call(session, "checkpoint", {**base, "op": "capture", "label": "base", "phase": 1}))["checkpoint"]
    (root / "a.txt").write_text("two\n", encoding="utf-8")
    second = (await bb_call(session, "checkpoint", {**base, "op": "capture", "label": "accepted", "phase": 1}))["checkpoint"]
    for kind, body in (("prompt", "Do **phase one**."), ("note", "Done.")):
        await bb_call(session, "board_post", {**base, "kind": kind, "body": body, "phase": 1, "mentions": ["phase:1"]})
    return {"base": base, "board_id": created["board"]["id"], "first": first["id"], "second": second["id"]}


def bb_host_post(daemon: ContractDaemon, route: str, payload: Any, token: str | None = None) -> Any:
    """A POST of a plugin hook: a JSON body and the daemon token."""
    bearer = token if token is not None else bb_ask_token(daemon)
    headers = {"Content-Type": "application/json", "Authorization": f"Bearer {bearer}"}
    # UTF-8 as a hook sends it: ASCII escapes would make a long reply pass the body limit of the route.
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    return daemon.http_request("POST", route, body=body, headers=headers, timeout=30)


def bb_host_open_body(root: Any, slug: str = "wave", phase: int = 1, **overrides: Any) -> dict[str, Any]:
    return {
        "path": str(root), "plan": slug, "phase": phase, "role": "worker", "agent": "worker", "model": "sonnet",
        "prompt": "go", "session_id": "", "transcript_path": "", **overrides,
    }


async def bb_open_host_job(
    daemon: ContractDaemon, session: Any, root: Path, slug: str = "wave", phase: int = 1
) -> tuple[str, str]:
    """Open a host job on a phase and return its ID and its token, which sits in the token file of the daemon."""
    response = bb_host_post(daemon, "/host-jobs/open", bb_host_open_body(root, slug, phase))
    assert response.status == 200, response.body
    job_id = response.json()["job_id"]
    token = (daemon.home / "host-tokens" / job_id).read_text(encoding="utf-8").strip()
    return job_id, token


def bb_close_host_job(
    daemon: ContractDaemon, job_id: str, state: str = "succeeded", result: str = "done", model: str = ""
) -> None:
    payload = {"job_id": job_id, "state": state, "result": result, "model": model}
    response = bb_host_post(daemon, "/host-jobs/close", payload)
    assert response.status == 200, response.body


def bb_worker_post(daemon: ContractDaemon, route: str, payload: Any, **kwargs: Any) -> Any:
    """A POST of a worker: a JSON body and no browser headers."""
    return daemon.http_request("POST", route, body=payload, **kwargs)


def bb_ask_token(daemon: ContractDaemon) -> str:
    return str(json.loads((daemon.home / "daemon.json").read_text(encoding="utf-8"))["ask_token"])


def wait_until(check: Any, timeout_s: float = 10.0) -> Any:
    """Return the first truthy value of check, or fail after timeout_s."""
    deadline = time.monotonic() + timeout_s
    while not (value := check()):
        assert time.monotonic() < deadline, "condition not reached"
        time.sleep(0.05)
    return value
