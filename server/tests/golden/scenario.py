"""One fixed scenario that calls every MCP tool and every dashboard API route that the dashboard calls.

The scenario runs against the server that `tests.harness.refract_command()` starts. It uses only the public MCP and HTTP
interfaces and the fake worker CLIs of `tests/launchers.py`. `run_scenario` returns one `Step` for each call, in order.

Each response is scrubbed before it is saved or compared: the temporary paths, the port, and every UUID become
placeholders. A UUID gets a number by its first appearance, so a response that names another job than the saved
response names also differs.
"""

from __future__ import annotations

import asyncio
import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from tests.api.support import bb_ask_token, bb_host_open_body
from tests.contract.conftest import ContractDaemon, wait_for_file

_UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
BOARD_SLUG = "golden"
PHASES = [
    {"number": 1, "title": "Code", "files": ["src/a.py"], "depends_on": []},
    {"number": 2, "title": "Docs", "files": ["docs"], "depends_on": []},
]
_MENTIONS = ["role:review", "phase:2", "all"]


@dataclass(slots=True)
class Step:
    """One call and the scrubbed response of the server."""

    name: str
    kind: str  # "mcp", "http", or "sse"
    request: dict[str, Any]
    response: dict[str, Any]


class Scrubber:
    """Replace machine-specific text with placeholders, the same way on every run."""

    def __init__(self, directories: list[tuple[Path, str]], port: int) -> None:
        pairs: list[tuple[str, str]] = []
        for directory, placeholder in directories:
            for form in {str(directory), directory.as_posix(), str(directory.resolve()), directory.resolve().as_posix()}:
                pairs.append((form, placeholder))
        pairs.sort(key=lambda pair: len(pair[0]), reverse=True)
        self._pairs = pairs
        self._port = str(port)
        self._uuids: dict[str, str] = {}

    def text(self, value: str) -> str:
        for old, new in self._pairs:
            value = value.replace(old, new)
        value = value.replace(f"127.0.0.1:{self._port}", "127.0.0.1:<PORT>")
        return _UUID.sub(self._uuid, value)

    def _uuid(self, match: re.Match[str]) -> str:
        found = match.group(0).lower()
        return self._uuids.setdefault(found, f"<uuid:{len(self._uuids) + 1}>")

    def value(self, value: Any) -> Any:
        if isinstance(value, str):
            return self.text(value)
        if isinstance(value, list):
            return [self.value(item) for item in value]
        if isinstance(value, dict):
            return {self.text(str(key)): self.value(item) for key, item in value.items()}
        return value


def _write(path: Path, data: bytes) -> None:
    """Write exact bytes with a fixed mode, so the checkpoint manifest is the same on every platform."""
    path.write_bytes(data)
    path.chmod(0o644)


class _Scenario:
    def __init__(self, daemon: ContractDaemon) -> None:
        self.daemon = daemon
        self.repo = daemon.repo
        self.plain = daemon.tmp_path / "plain"
        (self.plain / "src").mkdir(parents=True)
        (self.plain / "docs").mkdir()
        _write(self.plain / "src" / "a.py", b"one\n")
        _write(self.plain / ".env", b"TOKEN=secret\n")
        # An empty repository has no commit, so only HEAD names its branch. Fix the name: the default depends on the machine.
        subprocess.run(["git", "symbolic-ref", "HEAD", "refs/heads/main"], cwd=self.repo, check=True, capture_output=True)
        self.scrubber = Scrubber(
            [(self.repo, "<REPO>"), (self.plain, "<PLAIN>"), (daemon.home, "<HOME>"), (daemon.tmp_path, "<TMP>")],
            daemon.port,
        )
        self.steps: list[Step] = []
        self.session: Any = None
        self.base = {"path": str(self.plain), "slug": BOARD_SLUG}

    # Recording -----------------------------------------------------------------------------------------------------

    def _add(self, name: str, kind: str, request: dict[str, Any], response: dict[str, Any]) -> dict[str, Any]:
        scrubbed = self.scrubber.value(response)
        self.steps.append(Step(f"{len(self.steps) + 1:03d}_{name}", kind, self.scrubber.value(request), scrubbed))
        return scrubbed

    async def mcp(self, name: str, tool: str, arguments: dict[str, Any], *, record: bool = True) -> dict[str, Any]:
        """Call an MCP tool. The response keeps `is_error`, the JSON text, and the structured content."""
        result = await self.session.call_tool(tool, arguments)
        text = getattr(result.content[0], "text", "") if result.content else ""
        try:
            body: Any = json.loads(text)
        except ValueError:
            body = {"text": text}
        structured = result.structured_content
        response = {"is_error": bool(result.is_error), "body": body, "has_structured": structured is not None}
        if structured is not None and structured != body:
            response["structured"] = structured
        if not record:
            return response
        self._add(name, "mcp", {"tool": tool, "arguments": arguments}, response)
        return response

    def _headers(self, method: str, with_csrf: bool) -> dict[str, str]:
        headers = {"Origin": self.daemon.base_url, "Sec-Fetch-Site": "same-origin"}
        if with_csrf:
            headers["X-Refract-Dashboard"] = "1"
        if method != "GET":
            headers["Content-Type"] = "application/json"
        return headers

    async def http(
        self, name: str, method: str, path: str, body: Any = None, *, with_csrf: bool = True, record: bool = True
    ) -> dict[str, Any]:
        """Call a dashboard route as the dashboard does: same-origin headers and the dashboard header."""
        raw = await asyncio.to_thread(
            self.daemon.http_request, method, path, body=body, headers=self._headers(method, with_csrf), timeout=20.0
        )
        text = raw.body.decode("utf-8", errors="replace")
        try:
            parsed: Any = json.loads(text) if text else None
        except ValueError:
            parsed = {"text": text}
        response = {"status": raw.status, "content_type": raw.headers.get("content-type"), "body": parsed}
        if not record:
            return response
        self._add(name, "http", {"method": method, "path": path, "body": body}, response)
        return response

    async def hook(self, name: str, path: str, body: dict[str, Any]) -> dict[str, Any]:
        """POST a hook route with the daemon token. The token is not part of the saved request."""
        headers = {"Content-Type": "application/json", "Authorization": f"Bearer {bb_ask_token(self.daemon)}"}
        raw = await asyncio.to_thread(self.daemon.http_request, "POST", path, body=body, headers=headers, timeout=20.0)
        response = {"status": raw.status, "content_type": raw.headers.get("content-type"), "body": raw.json()}
        self._add(name, "http", {"method": "POST", "path": path, "body": body}, response)
        return response

    async def events(self, name: str) -> None:
        """Open the event stream, read its first frame, and close it."""

        def read() -> dict[str, Any]:
            import http.client

            connection = http.client.HTTPConnection("127.0.0.1", self.daemon.port, timeout=10.0)
            try:
                connection.request("GET", "/dashboard/api/events", headers=self._headers("GET", True))
                response = connection.getresponse()
                first = response.readline().decode("utf-8")
                return {
                    "status": response.status,
                    "content_type": response.getheader("content-type"),
                    "cache_control": response.getheader("cache-control"),
                    "first_line": first,
                }
            finally:
                connection.close()

        await self._add_async(name, "sse", {"method": "GET", "path": "/dashboard/api/events"}, read)

    async def _add_async(self, name: str, kind: str, request: dict[str, Any], read: Any) -> None:
        self._add(name, kind, request, await asyncio.to_thread(read))

    # Helpers -------------------------------------------------------------------------------------------------------

    async def submit(self, name: str, arguments: dict[str, Any]) -> str:
        response = await self.mcp(name, "submit", {"path": str(self.repo), "agent": "advise", **arguments})
        assert not response["is_error"], response
        return self._raw_job_id(response)

    @staticmethod
    def _raw_job_id(response: dict[str, Any]) -> str:
        return str(response["body"]["job"]["id"])

    async def wait_done(self, name: str, job_id: str, *, record: bool = True) -> dict[str, Any]:
        return await self.mcp(name, "wait", {"job_ids": [job_id], "timeout_s": 30}, record=record)

    async def settle_overview(self) -> None:
        """Wait until the overview names the branch of the progress snapshot; the server resolves it after the publish."""
        for _ in range(40):
            overview = await self.http("poll", "GET", "/dashboard/api/overview", record=False)
            snapshots = (overview["body"] or {}).get("coordinator_progress") or []
            if snapshots and all(item.get("branch") for item in snapshots):
                return
            await asyncio.sleep(0.25)
        raise TimeoutError("The overview did not name the branch of the progress snapshot.")

    async def wait_for_question(self, job_id: str) -> dict[str, Any]:
        waited: dict[str, Any] = {}
        for _ in range(60):
            waited = await self.mcp("poll", "wait", {"job_ids": [job_id], "timeout_s": 1}, record=False)
            if waited["body"].get("pending_question"):
                return waited
        raise TimeoutError(f"The job did not ask its question: {json.dumps(waited)[:1500]}")

    async def block_job(self, name: str, ready: str, **arguments: Any) -> str:
        job_id = await self.submit(name, {"prompt": f"E2E_MODE=block E2E_READY_NAME={ready}", **arguments})
        wait_for_file(self.daemon.ready_file(ready))
        return job_id

    # The scenario --------------------------------------------------------------------------------------------------

    async def run(self) -> list[Step]:
        async with self.daemon.mcp_session() as session:
            self.session = session
            await self.jobs()
            await self.questions()
            await self.progress()
            await self.board()
            await self.host_jobs()
            await self.checkpoints()
            await self.dashboard()
        return self.steps

    async def jobs(self) -> None:
        await self.mcp("list_empty", "list", {"path": str(self.repo)})
        await self.mcp("list_unknown_path", "list", {"path": str(self.repo / "missing")})
        ok = await self.submit("submit_ok", {"prompt": "Golden success job", "session": "golden-ok"})
        self.ok_job = ok
        await self.wait_done("wait_succeeded", ok)
        await self.mcp("submit_unknown_agent", "submit", {"path": str(self.repo), "agent": "nobody", "prompt": "x"})
        await self.mcp("submit_unknown_profile", "submit", {"path": str(self.repo), "agent": "advise", "prompt": "x", "profile": "nope"})
        await self.mcp("submit_missing_prompt", "submit", {"path": str(self.repo), "agent": "advise"})
        await self.mcp("wait_unknown_job", "wait", {"job_ids": ["no-such-job"], "timeout_s": 0})
        copy = await self.mcp("submit_from_job", "submit", {"path": str(self.repo), "from_job": ok, "fresh": True})
        await self.wait_done("wait_from_job", self._raw_job_id(copy))
        fail = await self.submit("submit_failing", {"prompt": "E2E_MODE=context_overflow", "session": "golden-fail"})
        await self.wait_done("wait_failed", fail)
        self.fail_job = fail
        # A running job, a queued job behind it in the same session, and the two kinds of cancel.
        head = await self.block_job("submit_running", "golden-head.ready", session="golden-serial")
        queued = await self.submit("submit_queued", {"prompt": "Stays queued", "session": "golden-serial"})
        await self.mcp("wait_running", "wait", {"job_ids": [head], "timeout_s": 0})
        await self.mcp("list_active", "list", {"path": str(self.repo)})
        await self.mcp("cancel_queued", "cancel", {"job_id": queued})
        await self.mcp("cancel_running", "cancel", {"job_id": head})
        await self.wait_done("wait_cancelled", head)
        await self.mcp("cancel_terminal", "cancel", {"job_id": head})
        await self.mcp("cancel_unknown_job", "cancel", {"job_id": "no-such-job"})
        self.cancelled_job = head
        await self.mcp("list_all", "list", {"path": str(self.repo)})

    async def questions(self) -> None:
        job_id = await self.submit("submit_ask", {"prompt": "E2E_MODE=ask E2E_ASK: Choose option", "session": "golden-ask"})
        waited = await self.wait_for_question(job_id)
        self._add("wait_pending_question", "mcp", {"tool": "wait", "arguments": {"job_ids": [job_id], "timeout_s": 1}}, waited)
        question_id = waited["body"]["pending_question"]["question_id"]
        await self.mcp("answer_stale_question", "answer", {"job_id": job_id, "answer": "no", "question_id": "no-such-question"})
        await self.mcp("answer_ok", "answer", {"job_id": job_id, "answer": "option-1", "question_id": question_id})
        await self.mcp("answer_twice", "answer", {"job_id": job_id, "answer": "option-2"})
        await self.wait_done("wait_after_answer", job_id)
        await self.mcp("answer_unknown_job", "answer", {"job_id": "no-such-job", "answer": "x"})
        self.ask_job = job_id

    async def progress(self) -> None:
        steps = [{"title": "Read the code", "status": "done"}, {"title": "Write the test", "status": "in_progress"}]
        await self.mcp("publish_progress_ok", "publish_progress", {"path": str(self.repo), "title": "Golden progress", "steps": steps})
        await self.mcp("publish_progress_bad_status", "publish_progress", {
            "path": str(self.repo), "title": "Golden progress", "steps": [{"title": "x", "status": "finished"}],
        })

    async def board(self) -> None:
        base = self.base
        await self.mcp("board_read_no_boards", "board_read", {"path": str(self.plain)})
        await self.mcp("board_read_unknown_board", "board_read", base)
        created = await self.mcp("board_write_create", "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
        await self.mcp("board_write_create_twice", "board_write", {**base, "op": "create", "data": {"phases": PHASES}})
        await self.mcp("board_read_list", "board_read", {"path": str(self.plain)})
        await self.mcp("board_read_board", "board_read", base)
        await self.mcp("board_read_unknown_phase", "board_read", {**base, "phase": 9})
        revision = created["body"]["board"]["revision"]
        state = await self.mcp("board_write_state", "board_write", {
            **base, "op": "state", "expected_revision": revision, "data": {"status": "ACTIVE", "state": {"current_phase": 1}},
        })
        await self.mcp("board_write_stale_revision", "board_write", {**base, "op": "state", "expected_revision": revision, "data": {"status": "ACTIVE"}})
        revision = state["body"]["board"]["revision"]
        phase = await self.mcp("board_write_phase", "board_write", {
            **base, "op": "phase", "expected_revision": revision, "data": {"number": 1, "status": "implementing"},
        })
        revision = phase["body"]["board"]["revision"]
        claims = await self.mcp("board_write_claims", "board_write", {
            **base, "op": "claims", "expected_revision": revision, "data": {"claims": {"1": ["src/a.py"], "2": ["docs"]}},
        })
        revision = claims["body"]["board"]["revision"]
        await self.mcp("board_write_claim_conflict", "board_write", {
            **base, "op": "claims", "expected_revision": revision, "data": {"claims": {"2": ["src/a.py"]}},
        })
        await self.mcp("board_write_debt_add", "board_write", {
            **base, "op": "debt_add", "expected_revision": revision, "data": {"phase": 2, "item": "Follow up on the docs", "owner": "human"},
        })
        await self.mcp("board_write_bad_data", "board_write", {**base, "op": "release", "expected_revision": revision, "data": {"phase": 0}})
        for kind in ("prompt", "note", "journal", "review", "message", "decision", "result"):
            await self.mcp(f"board_post_{kind}", "board_post", {**base, "kind": kind, "body": f"{kind} body", "phase": 1})
        await self.mcp("board_post_mentions", "board_post", {**base, "kind": "message", "body": "token=hunter2 for phase two", "mentions": _MENTIONS})
        await self.mcp("board_post_bad_mention", "board_post", {**base, "kind": "note", "body": "x", "mentions": ["bogus"]})
        await self.mcp("board_post_server_kind", "board_post", {**base, "kind": "question", "body": "x", "phase": 1})
        await self.mcp("board_read_posts", "board_read", {**base, "phase": 1})
        await self.mcp("board_read_after", "board_read", {**base, "after": 3})
        await self.mcp("board_read_post_ids", "board_read", {**base, "post_ids": [1, 2]})
        await self.mcp("board_read_journal", "board_read", {**base, "phase": 1, "view": "journal"})
        # A board job: submit binds it to phase 1, and the server adds its result post.
        job = await self.mcp("submit_board_job", "submit", {
            "path": str(self.plain), "agent": "worker", "prompt": "Golden board job", "session": BOARD_SLUG, "phase": 1,
        })
        await self.wait_done("wait_board_job", self._raw_job_id(job))
        await self.mcp("submit_board_job_unknown_phase", "submit", {
            "path": str(self.plain), "agent": "worker", "prompt": "x", "session": BOARD_SLUG, "phase": 9,
        })
        await self.mcp("board_read_after_job", "board_read", base)
        read = await self.mcp("board_read_debt_board", "board_read", base)
        debt_items = read["body"].get("debt") or []
        if debt_items:
            first = debt_items[0]
            debt_id = first.get("id") if isinstance(first, dict) else first
            await self.mcp("board_write_debt_remove", "board_write", {
                **base, "op": "debt_remove", "expected_revision": read["body"]["board"]["revision"], "data": {"id": debt_id},
            })
        self.board_id = read["body"]["board"]["id"]

    async def host_jobs(self) -> None:
        arguments = bb_host_open_body(self.plain, BOARD_SLUG, 2, prompt="Do phase 2.")

        async def post(name: str, route: str, payload: dict[str, Any]) -> dict[str, Any]:
            return await self.hook(name, route, payload)

        opened = await post("host_job_open_ok", "/host-jobs/open", arguments)
        await post("host_job_open_unknown_phase", "/host-jobs/open", {**arguments, "phase": 9})
        await post("host_job_open_unknown_board", "/host-jobs/open", {**arguments, "plan": "no-such-board"})
        job_id = str(opened["body"]["job_id"])
        done = {"job_id": job_id, "state": "succeeded", "result": "Phase 2 is implemented.", "model": ""}
        await post("host_job_close_ok", "/host-jobs/close", done)
        await post("host_job_close_twice", "/host-jobs/close", {**done, "result": "Again"})
        await post("host_job_close_unknown_job", "/host-jobs/close", {**done, "job_id": "no-such-job", "state": "failed"})
        second = await post("host_job_open_review", "/host-jobs/open", {**arguments, "phase": 1, "role": "review", "agent": "review", "prompt": "Review phase 1."})
        failed = {"job_id": str(second["body"]["job_id"]), "state": "failed", "result": "The review failed.", "model": ""}
        await post("host_job_close_failed", "/host-jobs/close", failed)

    async def checkpoints(self) -> None:
        base = self.base
        start = await self.mcp("checkpoint_capture_base", "checkpoint", {**base, "op": "capture", "label": "base", "phase": 1})
        await self.mcp("checkpoint_capture_no_label", "checkpoint", {**base, "op": "capture"})
        await self.mcp("checkpoint_capture_unknown_phase", "checkpoint", {**base, "op": "capture", "label": "x", "phase": 9})
        _write(self.plain / "src" / "a.py", b"two\n")
        _write(self.plain / "docs" / "b.md", b"doc\n")
        _write(self.plain / "other.txt", b"stray\n")
        end = await self.mcp("checkpoint_capture_candidate", "checkpoint", {**base, "op": "capture", "label": "candidate", "phase": 1})
        start_id, end_id = start["body"]["checkpoint"]["id"], end["body"]["checkpoint"]["id"]
        self.checkpoint_ids = (start_id, end_id)
        await self.mcp("checkpoint_diff", "checkpoint", {**base, "op": "diff", "base": start_id, "target": end_id})
        await self.mcp("checkpoint_diff_unknown", "checkpoint", {**base, "op": "diff", "base": start_id, "target": "no-such-checkpoint"})
        await self.mcp("checkpoint_restore_conflict", "checkpoint", {**base, "op": "restore", "target": start_id, "expected": start_id})
        await self.mcp("checkpoint_restore", "checkpoint", {**base, "op": "restore", "target": start_id, "expected": end_id})
        await self.mcp("board_read_checkpoints", "board_read", base)

    async def dashboard(self) -> None:
        h = self.http
        await self.settle_overview()
        await h("jobs_list", "GET", "/dashboard/api/jobs")
        await h("jobs_list_repo", "GET", f"/dashboard/api/jobs?repo={self.repo}")
        await h("jobs_list_show_all", "GET", "/dashboard/api/jobs?show_dismissed=1&show_removed=1")
        await h("job_detail", "GET", f"/dashboard/api/jobs/{self.ok_job}")
        await h("job_detail_unknown", "GET", "/dashboard/api/jobs/no-such-job")
        await h("job_output", "GET", f"/dashboard/api/jobs/{self.ok_job}/output?after=0")
        await h("job_output_unknown", "GET", "/dashboard/api/jobs/no-such-job/output?after=0")
        await h("overview", "GET", "/dashboard/api/overview")
        await h("live", "GET", "/dashboard/api/live")
        await h("quotas", "GET", "/dashboard/api/quotas")
        await h("update", "GET", "/dashboard/api/update")
        await h("session", "GET", "/dashboard/api/session")
        await h("login_disabled", "POST", "/dashboard/api/login", {"token": "wrong"})
        await h("logout", "POST", "/dashboard/api/logout", {})
        await self.events("events")
        await h("job_dismiss", "POST", f"/dashboard/api/jobs/{self.fail_job}/dismiss", {"dismissed": True})
        await h("jobs_list_after_dismiss", "GET", "/dashboard/api/jobs")
        await h("job_undismiss", "POST", f"/dashboard/api/jobs/{self.fail_job}/dismiss", {"dismissed": False})
        await h("job_dismiss_unknown", "POST", "/dashboard/api/jobs/no-such-job/dismiss", {"dismissed": True})
        await h("job_cancel_terminal", "POST", f"/dashboard/api/jobs/{self.cancelled_job}/cancel", {})
        await h("job_cancel_unknown", "POST", "/dashboard/api/jobs/no-such-job/cancel", {})
        await h("job_cancel_no_csrf_header", "POST", f"/dashboard/api/jobs/{self.cancelled_job}/cancel", {}, with_csrf=False)
        await h("job_answer_not_asking", "POST", f"/dashboard/api/jobs/{self.ask_job}/answer", {"answer": "x", "question_id": "1"})
        await h("job_answer_unknown", "POST", "/dashboard/api/jobs/no-such-job/answer", {"answer": "x", "question_id": "1"})
        copied = await h("jobs_submit_from_job", "POST", "/dashboard/api/jobs", {"from_job": self.ok_job, "fresh": True})
        copy_id = (copied["body"] or {}).get("job", {}).get("id") if isinstance(copied["body"], dict) else None
        await h("jobs_submit_from_job_unknown", "POST", "/dashboard/api/jobs", {"from_job": "no-such-job"})
        if copy_id:
            await self.wait_done("wait_dashboard_copy", str(copy_id), record=False)
        # Cancel a running job over HTTP.
        running = await self.block_job("submit_running_for_http", "golden-http.ready", session="golden-http")
        await h("job_cancel_running", "POST", f"/dashboard/api/jobs/{running}/cancel", {})
        await self.wait_done("wait_http_cancel", running, record=False)
        # A job that asks a question, answered over HTTP.
        asking = await self.submit("submit_ask_for_http", {"prompt": "E2E_MODE=ask E2E_ASK: Choose over HTTP", "session": "golden-http-ask"})
        pending = await self.wait_for_question(asking)
        question_id = pending["body"]["pending_question"]["question_id"]
        await h("job_answer_stale_question", "POST", f"/dashboard/api/jobs/{asking}/answer", {"answer": "x", "question_id": "no-such-question"})
        await h("job_answer", "POST", f"/dashboard/api/jobs/{asking}/answer", {"answer": "option-http", "question_id": question_id})
        await self.wait_done("wait_http_answer", asking, record=False)
        await h("session_questions", "GET", "/dashboard/api/session-questions")
        await h("session_questions_answer_unknown", "POST", "/dashboard/api/session-questions/no-such-ask/answer", {"reply": "x"})
        await h("boards_list", "GET", "/dashboard/api/boards")
        await h("board_detail", "GET", f"/dashboard/api/boards/{self.board_id}?after=0&limit=500")
        await h("board_detail_unknown", "GET", "/dashboard/api/boards/no-such-board?after=0&limit=500")
        start_id, end_id = self.checkpoint_ids
        await h("board_diff", "GET", f"/dashboard/api/boards/{self.board_id}/diff?base={start_id}&target={end_id}")
        await h("board_diff_unknown", "GET", f"/dashboard/api/boards/{self.board_id}/diff?base={start_id}&target=no-such-checkpoint")
        await h("board_journal", "GET", f"/dashboard/api/boards/{self.board_id}/phases/1/journal")
        await h("board_journal_unknown_phase", "GET", f"/dashboard/api/boards/{self.board_id}/phases/9/journal")
        # Close the progress snapshot that publish_progress wrote, then try again with the old stamp.
        overview = await h("overview_with_progress", "GET", "/dashboard/api/overview")
        stamp = _find_updated_at(overview["body"])
        if stamp is not None:
            await h("progress_close", "POST", "/dashboard/api/progress/close", {"repo_root": str(self.repo), "updated_at": stamp})
            await h("progress_close_again", "POST", "/dashboard/api/progress/close", {"repo_root": str(self.repo), "updated_at": stamp})
        await h("api_unknown_route", "GET", "/dashboard/api/no-such-route")
        await h("api_wrong_method", "DELETE", "/dashboard/api/overview")
        await h("memory", "GET", "/dashboard/api/memory")


def _find_updated_at(value: Any) -> str | None:
    """The `updated_at` of the progress snapshot in an overview response, or None."""
    if isinstance(value, dict):
        progress = value.get("coordinator_progress")
        for item in progress if isinstance(progress, list) else [progress] if isinstance(progress, dict) else []:
            if isinstance(item, dict) and isinstance(item.get("updated_at"), str):
                return item["updated_at"]
        for item in value.values():
            found = _find_updated_at(item)
            if found is not None:
                return found
    if isinstance(value, list):
        for item in value:
            found = _find_updated_at(item)
            if found is not None:
                return found
    return None


async def run_scenario(daemon: ContractDaemon) -> list[Step]:
    """Run the scenario against a started daemon and return its steps in call order."""
    return await _Scenario(daemon).run()
