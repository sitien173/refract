from __future__ import annotations

import asyncio
import json
import sqlite3
import threading
from itertools import pairwise
from types import SimpleNamespace
from typing import Any
from urllib.parse import unquote

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DASHBOARD_HEADER, DASHBOARD_HEADER_VALUE, DashboardState
from refract.api.http.events import event_stream
from refract.api.http.routes import register_dashboard_routes
from refract.models import ActionResult
from refract.runtime import OrchestrationError
from refract.scheduling.hub import Hub
from refract.store.schema import DDL
from tests.contract import conftest as contract_conftest

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon


async def api_request(
    app: Starlette,
    path: str,
    *,
    method: str = "POST",
    headers: tuple[tuple[str, str], ...] = (),
    body: bytes = b"{}",
    client_host: str = "127.0.0.1",
    scheme: str = "http",
    server_port: int = 8765,
) -> tuple[int, dict[str, Any], dict[str, str]]:
    sent: list[dict[str, Any]] = []
    received = False

    async def receive() -> dict[str, Any]:
        nonlocal received
        if received:
            return {"type": "http.disconnect"}
        received = True
        return {"type": "http.request", "body": body, "more_body": False}

    async def send(message: dict[str, Any]) -> None:
        sent.append(message)

    raw_path, _, query = path.partition("?")
    path_only = unquote(raw_path)
    header_list = list(headers)
    if not any(k.lower() == "host" for k, _ in header_list):
        header_list.append(("Host", f"127.0.0.1:{server_port}"))

    scope = {
        "type": "http",
        "http_version": "1.1",
        "method": method,
        "path": path_only,
        "raw_path": raw_path.encode(),
        "query_string": query.encode(),
        "headers": [(k.lower().encode(), v.encode()) for k, v in header_list],
        "client": (client_host, 1234),
        "server": ("127.0.0.1", server_port),
        "scheme": scheme,
        "root_path": "",
        "app": None,
    }
    await app(scope, receive, send)
    start = next(msg for msg in sent if msg["type"] == "http.response.start")
    chunks = [msg.get("body", b"") for msg in sent if msg["type"] == "http.response.body"]
    status_code = start["status"]
    raw_body = b"".join(chunks)
    resp_headers = {k.decode("latin1").lower(): v.decode("latin1") for k, v in start.get("headers", [])}
    try:
        parsed_json = json.loads(raw_body.decode("utf-8")) if raw_body else {}
    except ValueError:
        parsed_json = {"raw": raw_body.decode("utf-8", errors="replace")}
    return status_code, parsed_json, resp_headers


def valid_headers(
    *,
    origin: str = "http://127.0.0.1:8765",
    token_header: str = DASHBOARD_HEADER_VALUE,
    content_type: str = "application/json",
    sec_fetch_site: str | None = "same-origin",
) -> tuple[tuple[str, str], ...]:
    hdrs: list[tuple[str, str]] = [
        ("Origin", origin),
        (DASHBOARD_HEADER, token_header),
        ("Content-Type", content_type),
    ]
    if sec_fetch_site is not None:
        hdrs.append(("Sec-Fetch-Site", sec_fetch_site))
    return tuple(hdrs)


@pytest.mark.asyncio
async def test_dashboard_spa_shell_fallback_assets_and_traversal(tmp_path, monkeypatch) -> None:
    static = tmp_path / "app"
    static.mkdir()
    (static / "index.html").write_text("<main>Built dashboard shell</main>", encoding="utf-8")
    assets = static / "assets"
    assets.mkdir()
    (assets / "index-AbCd.js").write_bytes(b"export {}")
    monkeypatch.setattr("refract.api.http.routes._APP_STATIC_DIR", static, raising=False)
    app = Starlette(routes=register_dashboard_routes(DashboardState()))

    for path in ("/dashboard", "/dashboard/", "/dashboard/jobs/x", "/dashboard/targets"):
        status, body, headers = await api_request(app, path, method="GET")
        assert status == 200
        assert body["raw"] == "<main>Built dashboard shell</main>"
        assert headers.get("cache-control") == "no-cache"
        assert headers.get("x-content-type-options") == "nosniff"

    status, body, headers = await api_request(app, "/dashboard/assets/index-AbCd.js", method="GET")
    assert status == 200
    assert body["raw"] == "export {}"
    assert headers.get("cache-control") == "public, max-age=31536000, immutable"
    assert headers.get("x-content-type-options") == "nosniff"
    status, _, _ = await api_request(app, "/dashboard/assets/missing.js", method="GET")
    assert status == 404
    status, _, _ = await api_request(app, "/dashboard/assets/../index.html", method="GET")
    assert status == 404

    for path in ("/dashboard/", "/dashboard/assets/index-AbCd.js"):
        status, _, _ = await api_request(
            app,
            path,
            method="GET",
            headers=(("Host", "example.com"),),
        )
        assert status == 403

    status, _, _ = await api_request(
        app, "/dashboard/", method="GET", client_host="192.0.2.10"
    )
    assert status == 403


@pytest.mark.asyncio
async def test_nul_in_dashboard_asset_path_returns_404(tmp_path, monkeypatch) -> None:
    static = tmp_path / "app"
    (static / "assets").mkdir(parents=True)
    monkeypatch.setattr("refract.api.http.routes._APP_STATIC_DIR", static, raising=False)
    app = Starlette(routes=register_dashboard_routes(DashboardState()))

    status, _, _ = await api_request(app, "/dashboard/assets/a%00b", method="GET")
    assert status == 404


@pytest.mark.asyncio
async def test_unknown_dashboard_api_path_is_json_404_not_spa_shell() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState()))
    status, body, headers = await api_request(app, "/dashboard/api/nope", method="GET")
    assert status == 404
    assert body["code"] == "not_found"
    assert "raw" not in body
    assert headers.get("content-type", "").startswith("application/json")


class FakeRuntime:
    def __init__(self) -> None:
        self.cancel_calls: list[str] = []
        self.answer_calls: list[tuple[str, str, str | None]] = []
        self.answer_authors: list[str] = []
        self.jobs: dict[str, dict[str, Any]] = {}

    async def cancel(self, job_id: str) -> ActionResult:
        self.cancel_calls.append(job_id)
        if job_id == "missing":
            raise OrchestrationError("Job does not exist.", code="unknown_job")
        if job_id == "running-job":
            return ActionResult(success=True, job_id=job_id, state="running")
        return ActionResult(success=True, job_id=job_id, state="cancelled")

    async def job_answer(
        self, job_id: str, answer: str, expected_question_id: str | None = None, author_kind: str = "coordinator"
    ) -> ActionResult:
        self.answer_calls.append((job_id, answer, expected_question_id))
        self.answer_authors.append(author_kind)
        if job_id == "missing":
            raise OrchestrationError("Job does not exist.", code="unknown_job")
        if job_id == "terminal-job":
            raise OrchestrationError("Job is in terminal state.", code="invalid_state")
        if expected_question_id == "stale-qid":
            raise OrchestrationError(
                f"No question is pending for job {job_id}, or it expired.",
                code="invalid_state",
            )
        return ActionResult(success=True, job_id=job_id, state="running")


@pytest.mark.asyncio
async def test_csrf_rejection_matrix() -> None:
    runtime = FakeRuntime()
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    target_url = "/dashboard/api/jobs/job-1/cancel"

    # 1. Missing Origin
    hdrs = (
        (DASHBOARD_HEADER, DASHBOARD_HEADER_VALUE),
        ("Content-Type", "application/json"),
    )
    status, body, headers = await api_request(app, target_url, headers=hdrs)
    assert status == 403
    assert body["code"] == "csrf_rejected"
    assert headers.get("cache-control") == "no-store"
    assert "access-control-allow-origin" not in headers

    # 2. Origin: null
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(origin="null")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 3. Foreign Origin
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(origin="http://evil.com:8765")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 4. Port mismatch
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(origin="http://127.0.0.1:9999")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 4b. Malformed Origin port
    for malformed_origin in (
        "http://localhost:abc",
        "http://localhost:99999",
        "http://127.0.0.1:abc",
        "http://127.0.0.1:99999",
    ):
        status, body, _ = await api_request(
            app, target_url, headers=valid_headers(origin=malformed_origin)
        )
        assert status == 403
        assert body["code"] == "csrf_rejected"

    # 5. Scheme mismatch
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(origin="https://127.0.0.1:8765")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 6. Missing custom header X-Refract-Dashboard
    hdrs = (
        ("Origin", "http://127.0.0.1:8765"),
        ("Content-Type", "application/json"),
    )
    status, body, _ = await api_request(app, target_url, headers=hdrs)
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 7. Wrong custom header value
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(token_header="wrong-val")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 8. Sec-Fetch-Site: cross-site
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(sec_fetch_site="cross-site")
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"

    # 9. Non-JSON Content-Type
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(content_type="text/plain")
    )
    assert status in (400, 415)

    # 10. Malformed JSON body
    status, body, _ = await api_request(
        app, target_url, headers=valid_headers(), body=b"{bad-json"
    )
    assert status == 400
    assert body["code"] == "invalid_request"


@pytest.mark.asyncio
async def test_post_cancel_success_and_edge_cases() -> None:
    runtime = FakeRuntime()
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # Cancel queued job
    status, body, headers = await api_request(
        app, "/dashboard/api/jobs/job-1/cancel", headers=valid_headers(), body=b"{}"
    )
    assert status == 200
    assert body == {"job_id": "job-1", "state": "cancelled", "success": True}
    assert headers.get("cache-control") == "no-store"
    assert "access-control-allow-origin" not in headers

    # Cancel running job (may return running)
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/running-job/cancel", headers=valid_headers(), body=b"{}"
    )
    assert status == 200
    assert body == {"job_id": "running-job", "state": "running", "success": True}

    # Cancel unknown job -> 404
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/missing/cancel", headers=valid_headers(), body=b"{}"
    )
    assert status == 404
    assert body["code"] == "unknown_job"


@pytest.mark.asyncio
async def test_post_answer_matching_stale_and_validation() -> None:
    runtime = FakeRuntime()
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # Valid answer with matching question_id
    payload = json.dumps({"answer": "Proceed with step 2", "question_id": "q-1"}).encode()
    status, body, headers = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload
    )
    assert status == 200
    assert body == {"job_id": "job-1", "state": "running", "success": True}
    assert headers.get("cache-control") == "no-store"
    assert runtime.answer_calls == [("job-1", "Proceed with step 2", "q-1")]
    assert runtime.answer_authors == ["user"]

    # Stale question_id -> 409 invalid_state
    payload_stale = json.dumps({"answer": "Proceed", "question_id": "stale-qid"}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_stale
    )
    assert status == 409
    assert body["code"] == "invalid_state"

    # Bad answer payload (empty answer) -> 400
    payload_empty = json.dumps({"answer": "", "question_id": "q-1"}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_empty
    )
    assert status == 400
    assert body["code"] == "invalid_request"

    # Missing question_id -> 400 invalid_request without calling runtime
    runtime.answer_calls.clear()
    payload_missing_qid = json.dumps({"answer": "Proceed"}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_missing_qid
    )
    assert status == 400
    assert body["code"] == "invalid_request"
    assert runtime.answer_calls == []

    # Null question_id -> 400 invalid_request without calling runtime
    payload_null_qid = json.dumps({"answer": "Proceed", "question_id": None}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_null_qid
    )
    assert status == 400
    assert body["code"] == "invalid_request"
    assert runtime.answer_calls == []

    # Empty question_id -> 400 invalid_request without calling runtime
    payload_empty_qid = json.dumps({"answer": "Proceed", "question_id": ""}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_empty_qid
    )
    assert status == 400
    assert body["code"] == "invalid_request"
    assert runtime.answer_calls == []

    # Non-string question_id -> 400 invalid_request without calling runtime
    payload_non_str_qid = json.dumps({"answer": "Proceed", "question_id": 12345}).encode()
    status, body, _ = await api_request(
        app, "/dashboard/api/jobs/job-1/answer", headers=valid_headers(), body=payload_non_str_qid
    )
    assert status == 400
    assert body["code"] == "invalid_request"
    assert runtime.answer_calls == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "state",
    ["failed", "cancelled", "interrupted"],
    ids=["failed", "cancelled", "interrupted"],
)
async def test_post_dismiss_and_undismiss_allowed_states_preserves_updated_at(tmp_path: Any, state: str) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/repo")
        db.create_job(
            job_id="job-d",
            project_id=project.id,
            agent="advise",
            profile="balanced",
            prompt="hello",
            plan_json="{}",
            session="s1",
        )
        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET state = ?, updated_at = '2026-01-01T00:00:00+00:00' WHERE id = 'job-d'",
                (state,),
            )
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(database=db))))

        status, body, headers = await api_request(
            app,
            "/dashboard/api/jobs/job-d/dismiss",
            headers=valid_headers(),
            body=json.dumps({"dismissed": True}).encode(),
        )
        assert status == 200
        assert body == {"job_id": "job-d", "dismissed": True}
        assert headers.get("cache-control") == "no-store"
        record = db.job_record("job-d")
        assert record is not None
        assert record["dismissed"] == 1
        assert record["updated_at"] == "2026-01-01T00:00:00+00:00"

        status, body, _ = await api_request(
            app,
            "/dashboard/api/jobs/job-d/dismiss",
            headers=valid_headers(),
            body=json.dumps({"dismissed": False}).encode(),
        )
        assert status == 200
        assert body == {"job_id": "job-d", "dismissed": False}
        record = db.job_record("job-d")
        assert record is not None
        assert record["dismissed"] == 0
        assert record["updated_at"] == "2026-01-01T00:00:00+00:00"
    finally:
        db.close()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "state",
    ["queued", "running", "succeeded"],
    ids=["queued", "running", "succeeded"],
)
async def test_post_dismiss_refuses_non_dismissable_states_with_409(tmp_path: Any, state: str) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/repo")
        db.create_job(
            job_id="job-nd",
            project_id=project.id,
            agent="advise",
            profile="balanced",
            prompt="hello",
            plan_json="{}",
            session="s1",
        )
        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET state = ?, updated_at = '2026-01-01T00:00:00+00:00' WHERE id = 'job-nd'",
                (state,),
            )
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(database=db))))

        status, body, _ = await api_request(
            app,
            "/dashboard/api/jobs/job-nd/dismiss",
            headers=valid_headers(),
            body=json.dumps({"dismissed": True}).encode(),
        )
        assert status == 409
        assert body["code"] == "invalid_state"
        record = db.job_record("job-nd")
        assert record is not None
        assert record["dismissed"] == 0
        assert record["updated_at"] == "2026-01-01T00:00:00+00:00"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_dismiss_unknown_job_bad_body_csrf_and_inactive_runtime(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/repo")
        db.create_job(
            job_id="job-f",
            project_id=project.id,
            agent="advise",
            profile="balanced",
            prompt="hello",
            plan_json="{}",
            session="s1",
        )
        with db._connection:
            db._connection.execute("UPDATE jobs SET state = 'failed' WHERE id = 'job-f'")

        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(database=db))))

        # Unknown job -> 404 unknown_job
        status, body, _ = await api_request(
            app,
            "/dashboard/api/jobs/missing/dismiss",
            headers=valid_headers(),
            body=json.dumps({"dismissed": True}).encode(),
        )
        assert status == 404
        assert body["code"] == "unknown_job"

        # Bad bodies -> 400 invalid_request
        for raw_body in (
            b"{}",
            b'{"dismissed": "true"}',
            b'{"dismissed": 1}',
            b'{"dismissed": null}',
            b'{"dismissed": true, "extra": 1}',
            b"{bad-json",
            b"[]",
        ):
            status, body, _ = await api_request(
                app,
                "/dashboard/api/jobs/job-f/dismiss",
                headers=valid_headers(),
                body=raw_body,
            )
            assert status == 400
            assert body["code"] == "invalid_request"

        # CSRF refusal -> 403 csrf_rejected
        status, body, _ = await api_request(
            app,
            "/dashboard/api/jobs/job-f/dismiss",
            headers=((DASHBOARD_HEADER, DASHBOARD_HEADER_VALUE), ("Content-Type", "application/json")),
            body=b'{"dismissed": true}',
        )
        assert status == 403
        assert body["code"] == "csrf_rejected"

        status, body, _ = await api_request(
            app,
            "/dashboard/api/jobs/job-f/dismiss",
            headers=valid_headers(token_header="wrong"),
            body=b'{"dismissed": true}',
        )
        assert status == 403
        assert body["code"] == "csrf_rejected"

        # Non-loopback -> 403
        status, _, _ = await api_request(
            app,
            "/dashboard/api/jobs/job-f/dismiss",
            headers=valid_headers(),
            body=b'{"dismissed": true}',
            client_host="192.0.2.10",
        )
        assert status == 403

        # Inactive runtime -> 503
        inactive_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
        status, body, _ = await api_request(
            inactive_app,
            "/dashboard/api/jobs/job-f/dismiss",
            headers=valid_headers(),
            body=b'{"dismissed": true}',
        )
        assert status == 503
        assert body["code"] == "runtime_unavailable"
    finally:
        db.close()


def _attempt(db: Any, job_id: str, target: str, **columns: Any) -> None:
    """Record one finished attempt row; target, model, duration, and tokens live on attempts."""
    names = ", ".join(columns)
    marks = ", ".join("?" for _ in columns)
    with db._connection:
        db._connection.execute(
            "INSERT INTO attempts(job_id, seq, reason, target, state, started_at"
            + (", " + names if names else "") + ") VALUES (?, 1, 'initial', ?, 'succeeded', 'now'"
            + (", " + marks if marks else "") + ")",
            (job_id, target, *columns.values()),
        )


def _commit_lines(db: Any, job_id: str, lines: int) -> None:
    """Mark the first `lines` transcript lines as committed, as a finished append would."""
    with db._connection:
        db._connection.execute("UPDATE jobs SET events_committed=? WHERE id=?", (lines, job_id))


def _stats_test_app() -> tuple[Starlette, sqlite3.Connection]:
    connection = sqlite3.connect(":memory:", check_same_thread=False)
    connection.row_factory = sqlite3.Row
    connection.executescript(DDL)
    runtime = SimpleNamespace(database=SimpleNamespace(_connection=connection))
    return Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime))), connection


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_stats_api_returns_valid_body() -> None:
    app, connection = _stats_test_app()
    try:
        status, body, _ = await api_request(app, "/dashboard/api/stats?days=7", method="GET")
        assert status == 200
        assert body["days"] == 7
        assert body["bucket_s"] == 21600
        series = body["series"]
        assert len(series) in {28, 29}
        starts = [entry["start_s"] for entry in series]
        assert all(isinstance(value, int) for value in starts)
        assert starts == sorted(starts)
        assert all(
            later - earlier == 21600
            for earlier, later in pairwise(starts)
        )
        for entry in series:
            assert entry == {
                "start_s": entry["start_s"],
                "jobs_finished_by_state": {},
                "success_rate_by_target": {},
                "mean_attempt_duration_ms_by_project": {},
                "tokens_by_model": {},
                "attempts_by_reason": {},
                "new_sessions_by_target": {},
                "new_sessions_unknown": 0,
            }
        assert body["new_sessions"] == {
            "total": 0, "unknown_attempts": 0, "by_target": [], "by_agent": {}, "by_project": {},
        }
        assert body["tokens"]["total"] == {
            "input": 0,
            "uncached_input": 0,
            "output": 0,
            "cache_read": 0,
            "cache_write": 0,
            "jobs": 0,
            "cache_hit_ratio": 0.0,
        }
    finally:
        connection.close()


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_stats_api_uses_state_repos_for_project_duration_without_git(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess
    from datetime import UTC, datetime, timedelta

    from refract.api.http.repos import RepoInfo

    monkeypatch.setattr(
        subprocess,
        "run",
        lambda *args, **kwargs: (_ for _ in ()).throw(
            AssertionError("subprocess.run must never be called during /dashboard/api/stats")
        ),
    )

    connection = sqlite3.connect(":memory:", check_same_thread=False)
    connection.row_factory = sqlite3.Row
    connection.executescript(DDL)
    try:
        connection.execute("INSERT INTO projects(id, root, created_at) VALUES ('p1', '/repo', 'now')")
        connection.execute("INSERT INTO projects(id, root, created_at) VALUES ('p2', '/repo/.claude/worktrees/wt', 'now')")
        stamp = (datetime.now(UTC) - timedelta(minutes=1)).isoformat()
        for jid, pid, dur in (("j1", "p1", 100), ("j2", "p2", 300)):
            connection.execute(
                "INSERT INTO jobs(id, project_id, agent, profile, session, state, plan_json,"
                " created_at, finished_at, updated_at) VALUES (?, ?, 'worker', 'base', 's', 'succeeded', '{}', ?, ?, ?)",
                (jid, pid, stamp, stamp, stamp),
            )
            connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state,"
                " started_at, finished_at, duration_ms) VALUES (?, 1, 'initial', 't1', 'claude', 'm', 'succeeded', ?, ?, ?)",
                (jid, stamp, stamp, dur),
            )

        state = DashboardState(runtime=SimpleNamespace(database=SimpleNamespace(_connection=connection)))
        state.repos._entries = {
            "/repo": RepoInfo(repo_root="/repo", branch="main", removed=False),
            "/repo/.claude/worktrees/wt": RepoInfo(repo_root="/repo", branch="wt", removed=False),
        }
        app = Starlette(routes=register_dashboard_routes(state))

        status, body, _ = await api_request(app, "/dashboard/api/stats?days=1", method="GET")
        assert status == 200
        non_empty = [
            entry for entry in body["series"] if entry["mean_attempt_duration_ms_by_project"]
        ]
        assert len(non_empty) == 1
        assert non_empty[0]["mean_attempt_duration_ms_by_project"] == {"/repo": 200.0}
        assert all("mean_attempt_duration_ms_by_target" not in entry for entry in body["series"])
    finally:
        connection.close()


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_stats_api_rejects_days_two() -> None:
    app, connection = _stats_test_app()
    try:
        status, body, _ = await api_request(app, "/dashboard/api/stats?days=2", method="GET")
        assert status == 400
        assert "days" in body["error"]
    finally:
        connection.close()


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_stats_api_rejects_non_integer_timezone_offset() -> None:
    app, connection = _stats_test_app()
    try:
        status, body, _ = await api_request(
            app, "/dashboard/api/stats?tz_offset_minutes=no", method="GET"
        )
        assert status == 400
        assert "tz_offset_minutes" in body["error"]
    finally:
        connection.close()


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_stats_api_rejects_out_of_range_timezone_offset() -> None:
    app, connection = _stats_test_app()
    try:
        status, body, _ = await api_request(
            app, "/dashboard/api/stats?tz_offset_minutes=999999999999", method="GET"
        )
        assert status == 400
        assert body["error"] == "tz_offset_minutes must be an integer between -1440 and 1440"
    finally:
        connection.close()


@pytest.mark.asyncio
async def test_runtime_inactive_returns_503() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, headers = await api_request(
        app, "/dashboard/api/jobs/job-1/cancel", headers=valid_headers(), body=b"{}"
    )
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"

    # GET /dashboard/api/jobs also returns 503 when runtime is None
    status, body, headers = await api_request(
        app, "/dashboard/api/jobs", method="GET"
    )
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"


@pytest.mark.asyncio
async def test_get_jobs_contract_and_summary_keys(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="proj-1", root="/path/to/project")
    db.create_job(
        job_id="job-alpha",
        project_id=project.id,
        agent="agent-alpha",
        profile="balanced",
        prompt="run alpha",
        plan_json="{}",
        session="sess-1",
        from_job="job-orig",
    )
    with db._connection:
        db._connection.execute(
            "UPDATE jobs SET state='succeeded', failure_kind='transient' WHERE id='job-alpha'"
        )
    _attempt(db, "job-alpha", "target-1")

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, headers = await api_request(app, "/dashboard/api/jobs", method="GET")
    assert status == 200
    assert headers.get("cache-control") == "no-store"

    assert set(body.keys()) == {"jobs", "next_cursor", "options"}
    assert body["next_cursor"] is None
    assert body["options"] == {
        "states": ["succeeded"],
        "projects": [{"id": "proj-1", "root": "/path/to/project"}],
        "repos": [
            {
                "root": "/path/to/project",
                "worktrees": [
                    {
                        "project_id": "proj-1",
                        "root": "/path/to/project",
                        "branch": "",
                        "removed": False,
                    }
                ],
            }
        ],
        "agents": ["agent-alpha"],
        "targets": ["target-1"],
    }

    assert len(body["jobs"]) == 1
    job = body["jobs"][0]
    expected_keys = {
        "id", "state", "project_id", "project_root", "repo_root", "branch", "removed",
        "agent", "profile", "target", "effective_reasoning", "session", "from_job", "failure_kind", "dismissed",
        "created_at", "updated_at", "title", "host",
    }
    assert set(job.keys()) == expected_keys
    assert job["host"] is False
    assert job["effective_reasoning"] == ""
    assert job["dismissed"] is False
    assert job["repo_root"] is None
    assert job["branch"] is None
    assert job["removed"] is None
    assert job["id"] == "job-alpha"
    assert job["state"] == "succeeded"
    assert job["project_id"] == "proj-1"
    assert job["project_root"] == "/path/to/project"
    assert job["agent"] == "agent-alpha"
    assert job["profile"] == "balanced"
    assert job["target"] == "target-1"
    assert job["session"] == "sess-1"
    assert job["from_job"] == "job-orig"
    assert "retry_of" not in job
    assert job["failure_kind"] == "transient"
    db.close()


@pytest.mark.asyncio
async def test_get_jobs_filters_and_pagination(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    p1 = db.upsert_project(project_id="p1", root="/r1")
    p2 = db.upsert_project(project_id="p2", root="/r2")

    now = "2026-11-05T12:00:0"
    for i in range(4):
        job_id = f"job_num_{i}"
        db.create_job(
            job_id=job_id,
            project_id=p1.id if i < 2 else p2.id,
            agent="wf-1" if i % 2 == 0 else "wf-2",
            profile="balanced",
            prompt=f"p {i}",
            plan_json="{}",
            session="s",
        )
        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET created_at=?, state=? WHERE id=?",
                (f"{now}{i}+00:00", "running" if i == 0 else "succeeded", job_id),
            )
        _attempt(db, job_id, f"tg-{i % 2}")

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # Filtering by state
    status, body, _ = await api_request(app, "/dashboard/api/jobs?state=running", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 1
    assert body["jobs"][0]["id"] == "job_num_0"
    # Options remain unfiltered
    assert body["options"]["states"] == ["running", "succeeded"]

    # Filtering by project
    status, body, _ = await api_request(app, f"/dashboard/api/jobs?project={p2.id}", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 2
    assert {j["id"] for j in body["jobs"]} == {"job_num_2", "job_num_3"}

    # Filtering by q with wildcards (e.g. "_" in job id)
    status, body, _ = await api_request(app, "/dashboard/api/jobs?q=_num_", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 4

    # Pagination: limit=2
    status, body, _ = await api_request(app, "/dashboard/api/jobs?limit=2", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 2
    assert [j["id"] for j in body["jobs"]] == ["job_num_3", "job_num_2"]
    cursor = body["next_cursor"]
    assert cursor is not None

    status, body, _ = await api_request(app, f"/dashboard/api/jobs?limit=2&cursor={cursor}", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 2
    assert [j["id"] for j in body["jobs"]] == ["job_num_1", "job_num_0"]
    assert body["next_cursor"] is None

    # Invalid limit -> 400
    status, body, _ = await api_request(app, "/dashboard/api/jobs?limit=0", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    status, body, _ = await api_request(app, "/dashboard/api/jobs?limit=201", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    status, body, _ = await api_request(app, "/dashboard/api/jobs?limit=abc", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    # Invalid cursor -> 400
    status, body, _ = await api_request(app, "/dashboard/api/jobs?cursor=invalid-cursor", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    # Rejects non-loopback
    status, _, _ = await api_request(app, "/dashboard/api/jobs", method="GET", client_host="192.0.2.10")
    assert status == 403

    db.close()


@pytest.mark.asyncio
async def test_get_jobs_reads_no_result_files(tmp_path: Any, monkeypatch: Any) -> None:
    from pathlib import Path

    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="proj", root="/proj")
    db.create_job(
        job_id="job-1",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="hello",
        plan_json="{}",
        session="sess",
    )

    def explode(*args, **kwargs):
        raise RuntimeError("Result file was accessed during list query!")

    monkeypatch.setattr(Database, "result_path", explode)
    monkeypatch.setattr(Path, "read_text", explode)

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
    assert status == 200
    assert len(body["jobs"]) == 1
    assert body["jobs"][0]["id"] == "job-1"
    db.close()


def assert_no_forbidden_keys(obj: Any) -> None:
    forbidden = {"token", "future", "deadline", "execution_plan", "plan_json", "pgid"}
    if isinstance(obj, dict):
        for k, v in obj.items():
            assert k not in forbidden, f"Forbidden key '{k}' found at key in response!"
            assert_no_forbidden_keys(v)
    elif isinstance(obj, list):
        for item in obj:
            assert_no_forbidden_keys(item)


@pytest.mark.asyncio
async def test_get_job_detail_contract_and_forbidden_keys(tmp_path: Any) -> None:
    from refract.scheduling.asks import PendingQuestion
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="proj-1", root="/path/to/project")
    db.create_job(
        job_id="job-detail-test",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="the prompt string",
        plan_json='{"forbidden": "plan"}',
        session="sess-1",
        from_job="job-source",
    )
    with db._connection:
        db._connection.execute(
            """UPDATE jobs SET
                state='succeeded',
                failure_kind=NULL,
                error='an error message',
                pgid=1234,
                started_at='2026-11-05T12:01:00+00:00',
                finished_at='2026-11-05T12:02:00+00:00'
            WHERE id='job-detail-test'"""
        )
    _attempt(
        db, "job-detail-test", "target-main", model="claude-3", duration_ms=450, tok_context_used=100,
        tok_context_window=200, tok_input=50, tok_output=25, tok_cache_read=10, tok_cache_write=5,
    )
    db.results_dir.mkdir(parents=True, exist_ok=True)
    db.result_path("job-detail-test").write_text("the result text", encoding="utf-8")

    class FakeAskRegistry:
        def get_pending(self, job_id: str) -> Any:
            if job_id == "job-detail-test":
                return PendingQuestion(
                    question_id="q-42",
                    text="Should we continue?",
                )
            return None

    runtime = SimpleNamespace(database=db, ask_registry=FakeAskRegistry())
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, headers = await api_request(
        app, "/dashboard/api/jobs/job-detail-test", method="GET"
    )
    assert status == 200
    assert headers.get("cache-control") == "no-store"

    expected_keys = {
        "id", "state", "project_id", "project_root", "agent", "profile",
        "target", "session", "from_job", "failure_kind", "dismissed", "created_at", "updated_at",
        "started_at", "finished_at", "prompt", "result", "pending_question", "steps", "timeout_s", "target_count",
        "reasoning", "effective_reasoning",
        "attempts", "title", "host", "backend_session_id",
    }
    assert set(body.keys()) == expected_keys
    assert body["dismissed"] is False
    assert body["effective_reasoning"] == ""
    assert body["id"] == "job-detail-test"
    assert body["state"] == "succeeded"
    assert body["project_id"] == "proj-1"
    assert body["project_root"] == "/path/to/project"
    assert body["agent"] == "advise"
    assert body["profile"] == "balanced"
    assert body["target"] == "target-main"
    assert body["session"] == "sess-1"
    assert body["from_job"] == "job-source"
    assert body["failure_kind"] is None
    assert body["started_at"] == "2026-11-05T12:01:00+00:00"
    assert body["finished_at"] == "2026-11-05T12:02:00+00:00"
    assert body["prompt"] == "the prompt string"
    assert (body["timeout_s"], body["target_count"], body["reasoning"]) == (None, None, "")

    result = body["result"]
    assert set(result.keys()) == {"text", "error", "failure_kind", "model", "duration_ms", "tokens"}
    assert result["text"] == "the result text"
    assert result["error"] == "an error message"
    assert result["failure_kind"] is None
    assert result["model"] == "claude-3"
    assert result["duration_ms"] == 450
    assert result["tokens"] == {
        "context_used": 100,
        "context_window": 200,
        "input": 50,
        "output": 25,
        "cache_read": 10,
        "cache_write": 5,
    }

    assert body["pending_question"] == {"question_id": "q-42", "text": "Should we continue?"}
    assert body["steps"] is None

    # Assert forbidden keys are absent recursively at all depths
    assert_no_forbidden_keys(body)

    # When no question is pending, pending_question is None
    class EmptyAskRegistry:
        def get_pending(self, job_id: str) -> Any:
            return None

    runtime_no_q = SimpleNamespace(database=db, ask_registry=EmptyAskRegistry())
    app_no_q = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime_no_q)))
    status, body_no_q, _ = await api_request(
        app_no_q, "/dashboard/api/jobs/job-detail-test", method="GET"
    )
    assert status == 200
    assert body_no_q["pending_question"] is None

    # Unknown job -> 404 unknown_job
    status, body_404, _ = await api_request(
        app, "/dashboard/api/jobs/nonexistent-job", method="GET"
    )
    assert status == 404
    assert body_404["code"] == "unknown_job"

    # Rejects non-loopback
    status, _, _ = await api_request(
        app, "/dashboard/api/jobs/job-detail-test", method="GET", client_host="192.0.2.10"
    )
    assert status == 403

    db.close()


@pytest.mark.asyncio
async def test_get_output_1200_events_pagination(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-stream",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="p",
        plan_json="{}",
        session="s",
    )
    with db._connection:
        db._connection.execute("UPDATE jobs SET state='running' WHERE id='job-stream'")

    # Write 1200 events
    db.streams_dir.mkdir(parents=True, exist_ok=True)
    events = [{"kind": f"evt-{i}", "data": {"num": i}} for i in range(1, 1201)]
    stream_content = "".join(json.dumps(e) + "\n" for e in events)
    db.stream_path("job-stream").write_text(stream_content, encoding="utf-8")
    _commit_lines(db, "job-stream", len(events))

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # Page 1: after=0 (default)
    status, body, headers = await api_request(app, "/dashboard/api/jobs/job-stream/output", method="GET")
    assert status == 200
    assert headers.get("cache-control") == "no-store"
    assert body["available"] is True
    assert body["state"] == "running"
    assert body["terminal"] is False
    assert len(body["events"]) == 500
    assert body["events"][0]["seq"] == 1
    assert body["events"][-1]["seq"] == 500
    assert body["next"] == 500
    assert body["has_more"] is True

    # Page 2: after=500
    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-stream/output?after=500", method="GET")
    assert status == 200
    assert len(body["events"]) == 500
    assert body["events"][0]["seq"] == 501
    assert body["events"][-1]["seq"] == 1000
    assert body["next"] == 1000
    assert body["has_more"] is True

    # Page 3: after=1000
    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-stream/output?after=1000", method="GET")
    assert status == 200
    assert len(body["events"]) == 200
    assert body["events"][0]["seq"] == 1001
    assert body["events"][-1]["seq"] == 1200
    assert body["next"] == 1200
    assert body["has_more"] is False

    db.close()


@pytest.mark.asyncio
async def test_get_output_partial_final_line_withheld(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-partial",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="p",
        plan_json="{}",
        session="s",
    )
    with db._connection:
        db._connection.execute("UPDATE jobs SET state='running' WHERE id='job-partial'")

    db.streams_dir.mkdir(parents=True, exist_ok=True)
    # 2 complete lines and 1 partial line with no trailing \n
    content = json.dumps({"kind": "evt-1"}) + "\n" + json.dumps({"kind": "evt-2"}) + "\n" + '{"kind": "evt-incomplete"'
    db.stream_path("job-partial").write_text(content, encoding="utf-8")
    _commit_lines(db, "job-partial", 2)

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-partial/output", method="GET")
    assert status == 200
    assert len(body["events"]) == 2
    assert [e["seq"] for e in body["events"]] == [1, 2]
    assert body["next"] == 2
    assert body["has_more"] is False
    assert body["available"] is True

    db.close()


@pytest.mark.asyncio
async def test_get_output_authoritative_seq_and_invalid_utf8(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-seq-test",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="p",
        plan_json="{}",
        session="s",
    )
    with db._connection:
        db._connection.execute("UPDATE jobs SET state='running' WHERE id='job-seq-test'")

    db.streams_dir.mkdir(parents=True, exist_ok=True)
    line1 = (json.dumps({"kind": "evt-1", "seq": 999}) + "\n").encode("utf-8")
    line2 = (json.dumps({"kind": "evt-2", "seq": "not-an-int"}) + "\n").encode("utf-8")
    line3 = b'{"kind": "evt-\xff-corrupt", "data": {}}\n'

    stream_file = db.stream_path("job-seq-test")
    stream_file.write_bytes(line1 + line2 + line3)
    _commit_lines(db, "job-seq-test", 3)

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-seq-test/output", method="GET")
    assert status == 200
    assert len(body["events"]) == 3
    assert body["events"][0]["seq"] == 1
    assert body["events"][0]["kind"] == "evt-1"
    assert body["events"][1]["seq"] == 2
    assert body["events"][1]["kind"] == "evt-2"
    assert body["events"][2]["seq"] == 3
    assert body["next"] == 3

    db.close()


@pytest.mark.asyncio
async def test_get_output_missing_stream_file(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-done",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="p",
        plan_json="{}",
        session="s",
    )
    with db._connection:
        db._connection.execute("UPDATE jobs SET state='succeeded' WHERE id='job-done'")

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-done/output", method="GET")
    assert status == 200
    assert body == {
        "events": [],
        "next": 0,
        "has_more": False,
        "available": False,
        "state": "succeeded",
        "terminal": True,
    }
    db.close()


@pytest.mark.asyncio
async def test_get_output_invalid_after_and_unknown_job(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    project = db.upsert_project(project_id="p1", root="/p1")
    db.create_job(
        job_id="job-val",
        project_id=project.id,
        agent="advise",
        profile="balanced",
        prompt="p",
        plan_json="{}",
        session="s",
    )

    runtime = SimpleNamespace(database=db)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # after < 0 -> 400 invalid_request
    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-val/output?after=-1", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    # after non-int -> 400 invalid_request
    status, body, _ = await api_request(app, "/dashboard/api/jobs/job-val/output?after=abc", method="GET")
    assert status == 400
    assert body["code"] == "invalid_request"

    # Unknown job -> 404 unknown_job
    status, body, _ = await api_request(app, "/dashboard/api/jobs/no-such-job/output", method="GET")
    assert status == 404
    assert body["code"] == "unknown_job"

    db.close()


@pytest.mark.asyncio
async def test_get_targets_contract() -> None:
    from refract.models import ConfigHealth, TargetView

    targets = [
        TargetView(
            id="tgt-1", model="gpt-4o", backend="codex",
            max_concurrency=4, active=1, healthy=True, circuit_open_until="",
            breaker_state="closed", cooldown_s=60, probing=False,
        ),
        TargetView(
            id="tgt-2", model="claude-3-5", backend="claude",
            max_concurrency=2, active=0, healthy=True, circuit_open_until="",
            breaker_state="closed", cooldown_s=60, probing=False,
        ),
    ]
    health = ConfigHealth(valid=True, source_path="/path/to/config.toml")
    runtime = SimpleNamespace(targets=lambda: targets, config_health=health)
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, headers = await api_request(app, "/dashboard/api/targets", method="GET")
    assert status == 200
    assert headers.get("cache-control") == "no-store"
    assert "targets" in body
    assert "config" in body
    assert len(body["targets"]) == 2
    assert body["targets"][0]["id"] == "tgt-1"
    assert body["targets"][0]["model"] == "gpt-4o"
    assert body["config"]["valid"] is True
    assert body["config"]["source_path"] == "/path/to/config.toml"


@pytest.mark.asyncio
async def test_api_fallback_404_and_loopback_matrix() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace())))

    # GET /dashboard/api/nope -> 404
    status, body, headers = await api_request(app, "/dashboard/api/nope", method="GET")
    assert status == 404
    assert body["code"] == "not_found"
    assert headers.get("cache-control") == "no-store"
    assert set(body.keys()) == {"error", "code", "unchanged", "recovery"}

    # POST /dashboard/api/nope -> 404
    status, body, _ = await api_request(app, "/dashboard/api/nope", method="POST")
    assert status == 404
    assert body["code"] == "not_found"

    # Unsupported method on registered API route (POST /dashboard/api/targets) -> 404 not_found
    status, body, _ = await api_request(app, "/dashboard/api/targets", method="POST")
    assert status == 404
    assert body["code"] == "not_found"
    assert body["unchanged"] == "Nothing was modified."

    # Non-loopback client on fallback -> 403
    status, _, _ = await api_request(app, "/dashboard/api/nope", method="GET", client_host="192.0.2.10")
    assert status == 403

    # Non-loopback client on targets -> 403
    status, _, _ = await api_request(app, "/dashboard/api/targets", method="GET", client_host="192.0.2.10")
    assert status == 403

    # Non-loopback client on output -> 403
    status, _, _ = await api_request(app, "/dashboard/api/jobs/job-1/output", method="GET", client_host="192.0.2.10")
    assert status == 403


@pytest.mark.asyncio
@pytest.mark.parametrize("path", ["/dashboard/api/cards", "/dashboard/api/cards/c1"])
@pytest.mark.parametrize("method", ["GET", "POST"])
async def test_removed_card_routes_return_fallback_404(path: str, method: str) -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace())))

    status, body, headers = await api_request(app, path, method=method)
    assert status == 404
    assert body["code"] == "not_found"
    assert "unchanged" in body
    assert "recovery" in body
    assert headers.get("cache-control") == "no-store"


def _csrf_request(headers: tuple[tuple[str, str], ...], *, scheme: str = "http", host: str = "127.0.0.1:8765"):
    from starlette.requests import Request

    return Request({
        "type": "http", "http_version": "1.1", "method": "POST", "path": "/", "raw_path": b"/", "query_string": b"",
        "headers": [(b"host", host.encode()), *[(k.lower().encode(), v.encode()) for k, v in headers]],
        "client": ("127.0.0.1", 1234), "server": ("127.0.0.1", 8765), "scheme": scheme, "root_path": "",
    })


_CSRF_REJECTIONS = [
    pytest.param({"origin": ""}, {}, 403, "csrf_rejected", "CSRF check failed: Origin header required", id="empty-origin"),
    pytest.param({"origin": "NULL"}, {}, 403, "csrf_rejected", "CSRF check failed: Origin header required", id="null-origin"),
    pytest.param({"origin": "not-a-url"}, {}, 403, "csrf_rejected", "CSRF check failed: non-loopback Origin", id="origin-without-host"),
    pytest.param({"origin": "http://evil.example:8765"}, {}, 403, "csrf_rejected", "CSRF check failed: non-loopback Origin", id="foreign-origin"),
    pytest.param({"origin": "https://127.0.0.1:8765"}, {}, 403, "csrf_rejected", "CSRF check failed: scheme mismatch", id="scheme-mismatch"),
    pytest.param({"origin": "http://localhost:8765"}, {}, 403, "csrf_rejected", "CSRF check failed: host mismatch", id="host-mismatch"),
    pytest.param({"origin": "http://127.0.0.1:abc"}, {}, 403, "csrf_rejected", "CSRF check failed: invalid Origin port", id="invalid-port"),
    pytest.param({"origin": "http://127.0.0.1:9999"}, {}, 403, "csrf_rejected", "CSRF check failed: port mismatch", id="port-mismatch"),
    pytest.param({"origin": "http://127.0.0.1"}, {}, 403, "csrf_rejected", "CSRF check failed: port mismatch", id="default-port-mismatch"),
    # Pins current behavior, not intended behavior: a loopback IPv6 origin is rejected today.
    pytest.param({"origin": "http://[::1]:8765"}, {"host": "[::1]:8765"}, 403, "csrf_rejected", "CSRF check failed: non-loopback Origin", id="ipv6-origin-currently-rejected"),
    pytest.param({"sec_fetch_site": "cross-site"}, {}, 403, "csrf_rejected", "CSRF check failed: Sec-Fetch-Site must be same-origin", id="cross-site"),
    pytest.param({"token_header": "0"}, {}, 403, "csrf_rejected", "CSRF check failed: missing or invalid dashboard header", id="wrong-dashboard-header"),
    pytest.param({"content_type": "text/plain"}, {}, 415, "unsupported_media_type", "Content-Type must be application/json", id="wrong-media-type"),
]


@pytest.mark.parametrize(("header_options", "request_options", "status", "code", "message"), _CSRF_REJECTIONS)
def test_check_csrf_rejects_with_status_and_message(header_options, request_options, status, code, message) -> None:
    from refract.api.http.common import check_csrf as _check_csrf

    response = _check_csrf(_csrf_request(valid_headers(**header_options), **request_options))
    assert response is not None
    body = json.loads(response.body)
    assert (response.status_code, body["code"], body["error"]) == (status, code, message)


@pytest.mark.parametrize(
    ("headers", "status", "message"),
    [
        pytest.param(
            (("Origin", "http://127.0.0.1:8765"), ("Content-Type", "application/json")),
            403,
            "CSRF check failed: missing or invalid dashboard header",
            id="missing-dashboard-header",
        ),
        pytest.param(
            (("Origin", "http://127.0.0.1:8765"), (DASHBOARD_HEADER, DASHBOARD_HEADER_VALUE)),
            415,
            "Content-Type must be application/json",
            id="missing-content-type",
        ),
    ],
)
def test_check_csrf_rejects_absent_headers(headers, status, message) -> None:
    from refract.api.http.common import check_csrf as _check_csrf

    response = _check_csrf(_csrf_request(headers))
    assert response is not None
    assert (response.status_code, json.loads(response.body)["error"]) == (status, message)


@pytest.mark.parametrize(
    ("headers", "scheme", "host"),
    [
        pytest.param(valid_headers(), "http", "127.0.0.1:8765", id="same-origin"),
        pytest.param(valid_headers(sec_fetch_site=None), "http", "127.0.0.1:8765", id="no-sec-fetch-site"),
        pytest.param(valid_headers(sec_fetch_site=" Same-Origin "), "http", "127.0.0.1:8765", id="sec-fetch-site-case-and-space"),
        pytest.param(valid_headers(content_type="Application/JSON; charset=utf-8"), "http", "127.0.0.1:8765", id="media-type-parameters"),
        pytest.param(valid_headers(origin="HTTP://127.0.0.1:8765"), "http", "127.0.0.1:8765", id="origin-scheme-case"),
        pytest.param(valid_headers(origin="http://127.0.0.1"), "http", "127.0.0.1", id="default-http-port"),
        pytest.param(valid_headers(origin="https://127.0.0.1"), "https", "127.0.0.1", id="default-https-port"),
    ],
)
def test_check_csrf_accepts_same_origin_requests(headers, scheme, host) -> None:
    from refract.api.http.common import check_csrf as _check_csrf

    assert _check_csrf(_csrf_request(headers, scheme=scheme, host=host)) is None


def _ask_app(runtime):
    return Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))


class _AskRegistry:
    def __init__(self, error: Exception | None = None) -> None:
        self.calls: list[dict[str, Any]] = []
        self.error = error

    async def ask(self, **kwargs):
        self.calls.append(kwargs)
        if self.error is not None:
            raise self.error
        return "the answer"


_ASK_BAD_REQUEST = [
    pytest.param(b"", "Malformed request body", id="empty-body"),
    pytest.param(b"not-json", "Malformed request body", id="invalid-json"),
    pytest.param(b"[1]", "Malformed request body", id="non-object"),
    pytest.param(b'{"question":"q"}', "token must be a non-empty string", id="missing-token"),
    pytest.param(b'{"token":"","question":"q"}', "token must be a non-empty string", id="empty-token"),
    pytest.param(b'{"token":"t"}', "question must be a non-empty string", id="missing-question"),
    pytest.param(b'{"token":"t","question":"  "}', "question must be a non-empty string", id="blank-question"),
    pytest.param(b'{"token":"t","question":"q","job_id":5}', "job_id must be a string", id="non-string-job-id"),
]


@pytest.mark.asyncio
@pytest.mark.parametrize(("body", "message"), _ASK_BAD_REQUEST)
@pytest.mark.python_only
async def test_ask_route_rejects_bad_requests(body, message) -> None:
    registry = _AskRegistry()
    status, parsed, _ = await api_request(_ask_app(SimpleNamespace(ask_registry=registry, config=SimpleNamespace())), "/ask", body=body)
    assert (status, parsed["error"], parsed["code"]) == (400, message, "invalid_request")
    assert registry.calls == []


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "runtime",
    [
        pytest.param(None, id="no-runtime"),
        pytest.param(SimpleNamespace(config=SimpleNamespace()), id="runtime-without-ask-registry"),
    ],
)
@pytest.mark.python_only
async def test_ask_route_reports_inactive_runtime_and_missing_registry(runtime) -> None:
    body = b'{"token":"t","question":"q"}'
    status, parsed, _ = await api_request(_ask_app(runtime), "/ask", body=body)
    assert (status, parsed["error"], parsed["code"]) == (503, "Refract runtime is not active", "runtime_unavailable")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("body", "headers", "path", "expected_job_id"),
    [
        pytest.param(b'{"token":"t","question":" q ","job_id":"from-body"}', (("X-Refract-Job-Id", "from-header"),), "/ask?job_id=from-query", "from-body", id="body-job-id"),
        pytest.param(b'{"token":"t","question":" q "}', (("X-Refract-Job-Id", "from-header"),), "/ask?job_id=from-query", "from-header", id="header-job-id"),
        pytest.param(b'{"token":"t","question":" q "}', (), "/ask?job_id=from-query", "from-query", id="query-job-id"),
        pytest.param(b'{"token":"t","question":" q "}', (), "/ask", None, id="no-job-id"),
    ],
)
async def test_ask_route_job_id_sources_and_default_timeout(body, headers, path, expected_job_id) -> None:
    registry = _AskRegistry()
    status, parsed, _ = await api_request(_ask_app(SimpleNamespace(ask_registry=registry, config=SimpleNamespace())), path, body=body, headers=headers)
    assert (status, parsed) == (200, {"answer": "the answer"})
    assert registry.calls == [{"token": "t", "question": " q ", "timeout_s": 300, "job_id": expected_job_id}]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("error", "status", "message", "code"),
    [
        pytest.param("auth", 403, "Forbidden", "forbidden", id="auth-error"),
        pytest.param("conflict", 409, "A question is already pending for this job", "conflict", id="conflict-error"),
    ],
)
@pytest.mark.python_only
async def test_ask_route_maps_registry_errors(error, status, message, code) -> None:
    from refract.scheduling.asks import AskAuthError, AskConflictError

    registry = _AskRegistry({"auth": AskAuthError("no"), "conflict": AskConflictError("busy")}[error])
    got_status, parsed, _ = await api_request(
        _ask_app(SimpleNamespace(ask_registry=registry, config=SimpleNamespace(ask_timeout_s=9))), "/ask",
        body=b'{"token":"t","question":"q"}',
    )
    assert (got_status, parsed["error"], parsed["code"]) == (status, message, code)
    assert registry.calls[0]["timeout_s"] == 9


@pytest.mark.asyncio
async def test_event_stream_emits_running_frames() -> None:
    hub = Hub()
    with hub.subscribe() as subscription:
        frames = event_stream(subscription, lambda: False)
        assert await anext(frames) == ": connected\n\n"
        hub.publish("job-1", "running")

        assert json.loads((await anext(frames)).removeprefix("data: ")) == {"job_id": "job-1", "kind": "running"}
        await frames.aclose()


def test_job_detail_reads_timeout_and_target_count_from_the_stored_plan(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        db.upsert_project(project_id="p", root="/p")
        plans = {
            "j-plan": {"selection": {"targets": ["a", "b", "c"], "timeout_s": 900}, "targets": []},
            "j-zero": {"selection": {"targets": ["a"], "timeout_s": 0}, "targets": []},
            "j-bad": {"selection": {"targets": "a", "timeout_s": "x"}},
        }
        for job_id, plan in plans.items():
            db.create_job(job_id=job_id, project_id="p", agent="advise", profile="b", prompt="x",
                          plan_json=json.dumps(plan), session="s")
        db.create_job(job_id="j-junk", project_id="p", agent="advise", profile="b", prompt="x",
                      plan_json="not json", session="s")

        seen = {job_id: (db.job_detail(job_id)["timeout_s"], db.job_detail(job_id)["target_count"])
                for job_id in (*plans, "j-junk")}
        assert seen == {
            "j-plan": (900, 3), "j-zero": (0, 1), "j-bad": (None, None), "j-junk": (None, None),
        }
    finally:
        db.close()


@pytest.mark.asyncio
async def test_job_detail_reads_reasoning_from_the_stored_plan(tmp_path: Any) -> None:
    from refract.store.database import Database

    class EmptyAskRegistry:
        def get_pending(self, job_id: str) -> Any:
            return None

    db = Database(tmp_path / "refract.db")
    try:
        db.upsert_project(project_id="p", root="/p")
        plans = {
            "j-high": {"selection": {"targets": ["a"], "timeout_s": 900, "reasoning": "high"}, "targets": []},
            "j-none": {"selection": {"targets": ["a"], "timeout_s": 0}, "targets": []},
            "j-bad": {"selection": {"targets": ["a"], "reasoning": 123}},
        }
        for job_id, plan in plans.items():
            db.create_job(
                job_id=job_id,
                project_id="p",
                agent="advise",
                profile="b",
                prompt="x",
                plan_json=json.dumps(plan),
                session="s",
            )
        db.create_job(
            job_id="j-junk",
            project_id="p",
            agent="advise",
            profile="b",
            prompt="x",
            plan_json="not json",
            session="s",
        )

        seen = {job_id: db.job_detail(job_id)["reasoning"] for job_id in (*plans, "j-junk")}
        assert seen == {"j-high": "high", "j-none": "", "j-bad": "", "j-junk": ""}

        runtime = SimpleNamespace(database=db, ask_registry=EmptyAskRegistry())
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        status, body, _ = await api_request(app, "/dashboard/api/jobs/j-high", method="GET")
        assert status == 200
        assert body["reasoning"] == "high"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_mcp_get_payload_does_not_include_dashboard_only_plan_fields(tmp_path: Any) -> None:
    from refract.api.mcp import tools
    from refract.store.database import Database

    class Asks:
        async def pending(self, job_id: str) -> None:
            return None

    db = Database(tmp_path / "refract.db")
    try:
        db.upsert_project(project_id="p", root="/p")
        db.create_job(job_id="j", project_id="p", agent="advise", profile="b", prompt="x",
                      plan_json=json.dumps({"selection": {"targets": ["a"], "timeout_s": 900}}), session="s")
        runtime = SimpleNamespace(database=db, ask_registry=Asks())
        payload = json.loads(await tools._job_response(runtime, db.job("j"), attempts=True))
    finally:
        db.close()

    assert "timeout_s" not in json.dumps(payload)
    assert "target_count" not in json.dumps(payload)
    assert set(payload) == {
        "job", "result", "truncated", "result_path", "pending_question", "failure_kind", "next_target", "model",
        "duration_ms", "tokens", "attempts", "steps", "error",
    }


def _quota_entry(
    provider: str,
    *,
    status: str = "ok",
    stale: bool = False,
    fetched_at: str | None = "2026-12-08T10:00:00+00:00",
    hint: str | None = None,
    windows: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    labels = {"claude": "Claude", "codex": "Codex", "antigravity": "Antigravity"}
    return {
        "id": provider,
        "label": labels[provider],
        "status": status,
        "stale": stale,
        "fetched_at": fetched_at,
        "hint": hint,
        "windows": [] if windows is None else windows,
    }


class _FakeQuotaMonitor:
    def __init__(
        self,
        *,
        probing: bool = True,
        entries: dict[str, dict[str, Any]] | None = None,
    ) -> None:
        self._probing = probing
        self._entries = entries or {}
        self.ttl_s = 300.0
        self.read_calls: list[str] = []
        self.force_calls: list[tuple[str, bool]] = []

    def probing_enabled(self) -> bool:
        return self._probing

    def read(self, provider: str, *, force: bool = False) -> dict[str, Any]:
        self.read_calls.append(provider)
        self.force_calls.append((provider, force))
        if provider in self._entries:
            return self._entries[provider]
        return _quota_entry(provider)


@pytest.mark.asyncio
async def test_get_quotas_returns_providers_in_order_and_contract_shape() -> None:
    monitor = _FakeQuotaMonitor(
        probing=True,
        entries={
            "claude": _quota_entry(
                "claude",
                windows=[
                    {
                        "id": "five_hour",
                        "label": "5h",
                        "used_percent": 22.0,
                        "window_minutes": 300,
                        "resets_at": "2026-12-08T12:10:00+00:00",
                    }
                ],
            ),
            "codex": _quota_entry(
                "codex",
                status="no_login",
                fetched_at=None,
                hint="Run `codex` once",
            ),
            "antigravity": _quota_entry(
                "antigravity",
                status="unavailable",
                fetched_at=None,
                hint="Start Antigravity",
            ),
        },
    )
    app = Starlette(
        routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(quotas=monitor)))
    )

    status, body, headers = await api_request(app, "/dashboard/api/quotas", method="GET")
    assert status == 200
    assert headers.get("cache-control") == "no-store"
    assert set(body.keys()) == {"probing", "providers", "poll_interval_s"}
    assert body["poll_interval_s"] == 300.0
    assert body["probing"] is True
    assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
    assert body["providers"][0]["label"] == "Claude"
    assert body["providers"][0]["windows"] == [
        {
            "id": "five_hour",
            "label": "5h",
            "used_percent": 22.0,
            "window_minutes": 300,
            "resets_at": "2026-12-08T12:10:00+00:00",
        }
    ]
    assert body["providers"][1]["status"] == "no_login"
    assert body["providers"][2]["status"] == "unavailable"


@pytest.mark.asyncio
async def test_get_quotas_reports_probing_false_when_disabled() -> None:
    monitor = _FakeQuotaMonitor(
        probing=False,
        entries={
            provider: _quota_entry(
                provider,
                status="disabled",
                fetched_at=None,
                hint="Quota probes are off",
            )
            for provider in ("claude", "codex", "antigravity")
        },
    )
    app = Starlette(
        routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(quotas=monitor)))
    )

    status, body, headers = await api_request(app, "/dashboard/api/quotas", method="GET")
    assert status == 200
    assert headers.get("cache-control") == "no-store"
    assert body["probing"] is False
    assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
    assert all(entry["status"] == "disabled" for entry in body["providers"])
    assert all(entry["hint"] == "Quota probes are off" for entry in body["providers"])


@pytest.mark.asyncio
async def test_get_quotas_returns_200_when_every_provider_reports_error() -> None:
    monitor = _FakeQuotaMonitor(
        probing=True,
        entries={
            provider: _quota_entry(
                provider,
                status="error",
                fetched_at=None,
                hint="HTTP 503",
            )
            for provider in ("claude", "codex", "antigravity")
        },
    )
    app = Starlette(
        routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(quotas=monitor)))
    )

    status, body, _ = await api_request(app, "/dashboard/api/quotas", method="GET")
    assert status == 200
    assert body["probing"] is True
    assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
    assert all(entry["status"] == "error" for entry in body["providers"])
    assert all(entry["hint"] == "HTTP 503" for entry in body["providers"])


@pytest.mark.asyncio
async def test_get_quotas_rejects_non_loopback_foreign_host_wrong_method_and_inactive_runtime() -> None:
    monitor = _FakeQuotaMonitor(probing=True)
    app = Starlette(
        routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(quotas=monitor)))
    )

    status, body, _ = await api_request(
        app, "/dashboard/api/quotas", method="GET", client_host="192.0.2.10"
    )
    assert status == 403
    assert body["code"] == "forbidden"

    status, body, _ = await api_request(
        app, "/dashboard/api/quotas", method="GET", headers=(("Host", "example.com"),)
    )
    assert status == 403
    assert body["code"] == "forbidden"

    status, body, _ = await api_request(app, "/dashboard/api/quotas", method="POST")
    assert status == 404
    assert body["code"] == "not_found"
    assert monitor.read_calls == []

    inactive_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, headers = await api_request(inactive_app, "/dashboard/api/quotas", method="GET")
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"


@pytest.mark.asyncio
async def test_get_quotas_runs_provider_reads_in_parallel_without_blocking_event_loop() -> None:
    loop_thread = threading.get_ident()
    all_started = threading.Barrier(3, timeout=5.0)
    release = threading.Event()
    worker_threads: dict[str, int] = {}

    class BlockingQuotas:
        ttl_s = 300.0

        def probing_enabled(self) -> bool:
            return True

        def read(self, provider: str, *, force: bool = False) -> dict[str, Any]:
            worker_threads[provider] = threading.get_ident()
            all_started.wait()
            assert release.wait(timeout=5.0)
            return _quota_entry(provider)

    app = Starlette(
        routes=register_dashboard_routes(
            DashboardState(runtime=SimpleNamespace(quotas=BlockingQuotas()))
        )
    )
    request_task = asyncio.create_task(api_request(app, "/dashboard/api/quotas", method="GET"))
    deadline = asyncio.get_running_loop().time() + 5.0
    while len(worker_threads) < 3 and not request_task.done():
        assert asyncio.get_running_loop().time() < deadline
        await asyncio.sleep(0.01)
    release.set()
    status, body, _ = await request_task
    assert status == 200
    assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
    assert set(worker_threads) == {"claude", "codex", "antigravity"}
    assert loop_thread not in worker_threads.values()


@pytest.mark.asyncio
async def test_runtime_owns_quota_monitor_and_serves_disabled_quotas(
    tmp_path: Any, monkeypatch: Any
) -> None:
    from refract.quotas import QuotaMonitor
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config as make_config

    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "0")
    runtime = Runtime(make_config(tmp_path / "home"))
    try:
        assert isinstance(getattr(runtime, "quotas", None), QuotaMonitor)
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        status, body, headers = await api_request(app, "/dashboard/api/quotas", method="GET")
        assert status == 200
        assert headers.get("cache-control") == "no-store"
        assert body["probing"] is False
        assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
        assert all(entry["status"] == "disabled" for entry in body["providers"])
        assert all(entry["hint"] == "Quota probes are off" for entry in body["providers"])

        status, body, _ = await api_request(app, "/dashboard/api/quotas?refresh=1", method="GET")
        assert status == 200
        assert body["probing"] is False
        assert all(entry["status"] == "disabled" for entry in body["providers"])
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_get_quotas_refresh_query_param_sets_force_only_when_1() -> None:
    monitor = _FakeQuotaMonitor(probing=True)
    app = Starlette(
        routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(quotas=monitor)))
    )

    status, _, _ = await api_request(app, "/dashboard/api/quotas", method="GET")
    assert status == 200
    assert sorted(monitor.force_calls) == sorted(
        [("claude", False), ("codex", False), ("antigravity", False)]
    )

    monitor.force_calls.clear()
    status, _, _ = await api_request(app, "/dashboard/api/quotas?refresh=1", method="GET")
    assert status == 200
    assert sorted(monitor.force_calls) == sorted(
        [("claude", True), ("codex", True), ("antigravity", True)]
    )

    for query in ("refresh=0", "refresh=true", "refresh=2", "refresh="):
        monitor.force_calls.clear()
        status, _, _ = await api_request(app, f"/dashboard/api/quotas?{query}", method="GET")
        assert status == 200
        assert sorted(monitor.force_calls) == sorted(
            [("claude", False), ("codex", False), ("antigravity", False)]
        )


def test_e2e_serve_seeded_disables_quota_probes_before_starting_daemon(monkeypatch: Any) -> None:
    from tests.e2e import serve_seeded
    from tests.harness import refract_command

    captured: dict[str, Any] = {}

    class FakeChild:
        def poll(self) -> int:
            return 0

        def wait(self, timeout: float | None = None) -> int:
            return 0

        def terminate(self) -> None:
            pass

        def kill(self) -> None:
            pass

    def fake_popen(cmd: list[str], *, cwd: Any = None, env: dict[str, str] | None = None) -> FakeChild:
        captured["cmd"] = cmd
        captured["quota_probe"] = None if env is None else env.get("REFRACT_QUOTA_PROBE")
        return FakeChild()

    monkeypatch.setenv("REFRACT_QUOTA_PROBE", "1")
    monkeypatch.setattr(serve_seeded, "seed", lambda _home: None)
    monkeypatch.setattr(serve_seeded, "install_launcher", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.signal, "signal", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.subprocess, "Popen", fake_popen)

    serve_seeded.main()

    prefix = refract_command()
    assert captured["cmd"][: len(prefix) + 1] == [*prefix, "serve"]
    assert captured["quota_probe"] == "0"


def test_e2e_serve_seeded_disables_update_checks_before_starting_daemon(monkeypatch: Any) -> None:
    from tests.e2e import serve_seeded

    captured: dict[str, Any] = {}

    class FakeChild:
        def poll(self) -> int:
            return 0

        def wait(self, timeout: float | None = None) -> int:
            return 0

        def terminate(self) -> None:
            pass

        def kill(self) -> None:
            pass

    def fake_popen(cmd: list[str], *, cwd: Any = None, env: dict[str, str] | None = None) -> FakeChild:
        captured["no_update_check"] = None if env is None else env.get("REFRACT_NO_UPDATE_CHECK")
        return FakeChild()

    monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", "0")
    monkeypatch.setattr(serve_seeded, "seed", lambda _home: None)
    monkeypatch.setattr(serve_seeded, "install_launcher", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.signal, "signal", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(serve_seeded.subprocess, "Popen", fake_popen)

    serve_seeded.main()

    assert captured["no_update_check"] == "1"


def test_contract_daemon_env_disables_update_checks(tmp_path: Any, monkeypatch: Any) -> None:
    from tests.contract.conftest import ContractDaemon

    monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", "0")
    daemon = ContractDaemon(tmp_path)
    assert daemon.env()["REFRACT_NO_UPDATE_CHECK"] == "1"


def _live_app(db: Any, pending: dict[str, Any] | None = None) -> Starlette:
    pending_map = pending or {}

    class FakeAskRegistry:
        def get_pending(self, job_id: str) -> Any:
            return pending_map.get(job_id)

    runtime = SimpleNamespace(database=db, ask_registry=FakeAskRegistry())
    return Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))


@pytest.mark.asyncio
async def test_get_live_empty_non_running_and_runtime_inactive(tmp_path: Any) -> None:
    from datetime import datetime

    from refract.store.database import Database

    inactive_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, headers = await api_request(inactive_app, "/dashboard/api/live", method="GET")
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"

    db = Database(tmp_path / "refract.db")
    try:
        app = _live_app(db)
        status, body, headers = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        assert headers.get("cache-control") == "no-store"
        assert set(body.keys()) == {"generated_at", "counts", "jobs"}
        parsed_ts = datetime.fromisoformat(body["generated_at"])
        assert parsed_ts.utcoffset() is not None
        assert parsed_ts.utcoffset().total_seconds() == 0
        assert body["counts"] == {"queued": 0, "running": 0}
        assert body["jobs"] == []

        project = db.upsert_project(project_id="proj-1", root="/proj")
        db.create_job(
            job_id="job-queued", project_id=project.id, agent="advise", profile="balanced",
            prompt="q", plan_json="{}", session="s",
        )
        db.create_job(
            job_id="job-done", project_id=project.id, agent="advise", profile="balanced",
            prompt="d", plan_json="{}", session="s",
        )
        db.start_job("job-done")
        db.finish_job("job-done", "succeeded", text="ok", target="t1")

        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        assert body["counts"] == {"queued": 1, "running": 0}
        assert body["jobs"] == []
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_running_jobs_steps_output_and_ordering(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        p1 = db.upsert_project(project_id="p1", root="/repo/one")
        p2 = db.upsert_project(project_id="p2", root="/repo/two")

        for job_id, pid, agent, started in (
            ("job-late", p2.id, "reviewer", "2026-12-08T10:02:00+00:00"),
            ("job-tie-b", p1.id, "worker", "2026-12-08T10:01:00+00:00"),
            ("job-tie-a", p1.id, "advise", "2026-12-08T10:01:00+00:00"),
        ):
            db.create_job(
                job_id=job_id, project_id=pid, agent=agent, profile="balanced",
                prompt="work", plan_json='{"secret":"hidden"}', session="s",
            )
            db.start_job(job_id)
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET started_at=?, updated_at=?, pgid=4321 WHERE id=?",
                    (started, started, job_id),
                )

        # Two attempts on job-tie-a: /live must expose the latest attempt's target, model, and steps.
        first_attempt = db.begin_attempt("job-tie-a", "old-target", "initial")
        assert first_attempt is not None
        db.update_attempt_steps(first_attempt, [{"title": "Old step", "status": "failed"}])
        db.finish_attempt(
            first_attempt, "failed", failure_kind="transient", replay_safe=True, model="old-model"
        )
        second_attempt = db.begin_attempt("job-tie-a", "target-main", "fallback")
        assert second_attempt is not None
        steps = [
            {"title": "Read files", "status": "done"},
            {"title": "Run tests", "status": "in_progress"},
        ]
        db.update_attempt_steps(second_attempt, steps)
        with db._connection:
            db._connection.execute("UPDATE attempts SET model=? WHERE id=?", ("gpt-5", second_attempt))

        db.append_stream("job-tie-a", [
            {"kind": "text", "ts": 1001, "data": "e1"},
            {"kind": "text", "ts": 1002, "data": "e2"},
            {"kind": "text", "ts": 1003, "data": "plain string"},
            {"kind": "tool", "data": {"name": "bash", "ok": True}},
            {"kind": "status", "ts": 1005, "data": [1, 2]},
        ])
        with db.stream_path("job-tie-a").open("ab") as handle:
            handle.write(b'{"kind": "text", "data": "uncommitted')

        app = _live_app(db)
        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        assert body["counts"] == {"queued": 0, "running": 3}
        assert [row["id"] for row in body["jobs"]] == ["job-tie-a", "job-tie-b", "job-late"]
        assert_no_forbidden_keys(body)

        first = body["jobs"][0]
        assert set(first.keys()) == {
            "id", "state", "agent", "profile", "target", "model", "project_root",
            "started_at", "updated_at", "steps", "pending_question", "events_committed", "latest",
        }
        assert first["state"] == "running"
        assert first["agent"] == "advise"
        assert first["profile"] == "balanced"
        assert first["target"] == "target-main"
        assert first["model"] == "gpt-5"
        assert first["project_root"] == "/repo/one"
        assert first["started_at"] == "2026-12-08T10:01:00+00:00"
        assert first["updated_at"] == "2026-12-08T10:01:00+00:00"
        assert first["steps"] == steps
        assert first["pending_question"] is False
        assert first["events_committed"] == 5
        assert first["latest"] == [
            {"seq": 3, "ts": 1003, "kind": "text", "text": "plain string"},
            {"seq": 4, "ts": None, "kind": "tool", "text": '{"name":"bash","ok":true}'},
            {"seq": 5, "ts": 1005, "kind": "status", "text": "[1,2]"},
        ]

        second = body["jobs"][1]
        assert second["target"] == ""
        assert second["model"] is None
        assert second["steps"] is None
        assert second["events_committed"] == 0
        assert second["latest"] == []
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_marks_pending_question(tmp_path: Any) -> None:
    from refract.scheduling.asks import PendingQuestion
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        for job_id in ("job-asking", "job-quiet"):
            db.create_job(
                job_id=job_id, project_id=project.id, agent="advise", profile="balanced",
                prompt="p", plan_json="{}", session="s",
            )
            db.start_job(job_id)

        app = _live_app(db, pending={"job-asking": PendingQuestion(question_id="q-1", text="Continue?")})
        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        by_id = {row["id"]: row for row in body["jobs"]}
        assert by_id["job-asking"]["state"] == "running"
        assert by_id["job-asking"]["pending_question"] is True
        assert by_id["job-quiet"]["state"] == "running"
        assert by_id["job-quiet"]["pending_question"] is False
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_caps_at_50_jobs_while_counts_report_all(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        for index in range(51):
            job_id = f"job-{index:02d}"
            db.create_job(
                job_id=job_id, project_id=project.id, agent="advise", profile="balanced",
                prompt="p", plan_json="{}", session="s",
            )
            db.start_job(job_id)
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET started_at=? WHERE id=?",
                    (f"2026-12-08T10:00:{index:02d}+00:00", job_id),
                )
        for index in range(2):
            db.create_job(
                job_id=f"queued-{index}", project_id=project.id, agent="advise", profile="balanced",
                prompt="p", plan_json="{}", session="s",
            )

        app = _live_app(db)
        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        assert body["counts"] == {"queued": 2, "running": 51}
        assert len(body["jobs"]) == 50
        assert [row["id"] for row in body["jobs"]] == [f"job-{index:02d}" for index in range(50)]
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_missing_or_unreadable_transcript_returns_empty_latest(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        for job_id, count in (("job-missing", 4), ("job-unreadable", 2)):
            db.create_job(
                job_id=job_id, project_id=project.id, agent="advise", profile="balanced",
                prompt="p", plan_json="{}", session="s",
            )
            db.start_job(job_id)
            _commit_lines(db, job_id, count)
        db.stream_path("job-unreadable").mkdir(parents=True)

        app = _live_app(db)
        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        by_id = {row["id"]: row for row in body["jobs"]}
        assert by_id["job-missing"]["events_committed"] == 4
        assert by_id["job-missing"]["latest"] == []
        assert by_id["job-unreadable"]["events_committed"] == 2
        assert by_id["job-unreadable"]["latest"] == []
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_truncates_event_text_to_200_chars(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/p1")
        db.create_job(
            job_id="job-long", project_id=project.id, agent="advise", profile="balanced",
            prompt="p", plan_json="{}", session="s",
        )
        db.start_job("job-long")
        long_str = "a" * 250
        long_dict = {"message": "b" * 250}
        db.append_stream("job-long", [
            {"kind": "text", "ts": 1, "data": long_str},
            {"kind": "json", "ts": 2, "data": long_dict},
        ])

        app = _live_app(db)
        status, body, _ = await api_request(app, "/dashboard/api/live", method="GET")
        assert status == 200
        latest = body["jobs"][0]["latest"]
        assert len(latest) == 2
        assert latest[0]["text"] == long_str[:200]
        assert len(latest[0]["text"]) == 200
        expected_json = json.dumps(long_dict, ensure_ascii=False, separators=(",", ":"))
        assert latest[1]["text"] == expected_json[:200]
        assert len(latest[1]["text"]) == 200
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_live_rejects_non_loopback_and_non_get(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        app = _live_app(db)
        status, body, _ = await api_request(
            app, "/dashboard/api/live", method="GET", client_host="192.0.2.10"
        )
        assert status == 403
        assert body["code"] == "forbidden"

        status, body, _ = await api_request(
            app, "/dashboard/api/live", method="GET", headers=(("Host", "example.com"),)
        )
        assert status == 403
        assert body["code"] == "forbidden"

        status, body, _ = await api_request(app, "/dashboard/api/live", method="POST")
        assert status == 404
        assert body["code"] == "not_found"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_overview_contract_active_order_counts_deadlines_steps_and_questions(tmp_path: Any) -> None:
    from datetime import datetime, timedelta

    from refract.scheduling.asks import PendingQuestion
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        p1 = db.upsert_project(project_id="p1", root="/repo/one")
        p2 = db.upsert_project(project_id="p2", root="/repo/two")

        t1 = "2026-12-08T08:00:00+00:00"
        t2 = "2026-12-08T08:05:00+00:00"
        t3 = "2026-12-08T08:10:00+00:00"

        # Queued job with timeout_s > 0 but no attempt -> deadline_at must be None.
        db.create_job(
            job_id="job-a-queued",
            project_id=p1.id,
            agent="worker",
            profile="base",
            prompt="queued prompt",
            plan_json=json.dumps({"selection": {"targets": ["t1"], "timeout_s": 600}, "targets": []}),
            session="s1",
        )
        # Running job with 2 attempts; deadline_at must use attempt 2 started_at, not job started_at.
        db.create_job(
            job_id="job-b-running",
            project_id=p2.id,
            agent="review",
            profile="strict",
            prompt="running prompt",
            plan_json=json.dumps({"selection": {"targets": ["t1", "t2"], "timeout_s": 300}, "targets": []}),
            session="s2",
        )
        # Running job sharing created_at with job-b-running (tie-break by id) and timeout_s == 0.
        db.create_job(
            job_id="job-c-zero-timeout",
            project_id=p1.id,
            agent="advise",
            profile="base",
            prompt="zero timeout prompt",
            plan_json=json.dumps({"selection": {"targets": ["t1"], "timeout_s": 0}, "targets": []}),
            session="s3",
        )
        # Running job without selection in plan_json -> timeout_s defaults to 0, deadline_at None.
        db.create_job(
            job_id="job-d-no-plan",
            project_id=p1.id,
            agent="general",
            profile="base",
            prompt="no plan prompt",
            plan_json="{}",
            session="s4",
        )
        # Terminal jobs must not appear in active or counts.
        db.create_job(
            job_id="job-done",
            project_id=p1.id,
            agent="general",
            profile="base",
            prompt="done",
            plan_json="{}",
            session="s5",
        )

        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET created_at=? WHERE id='job-a-queued'",
                (t1,),
            )
            db._connection.execute(
                "UPDATE jobs SET state='running', created_at=?, started_at=? WHERE id='job-b-running'",
                (t2, "2026-12-08T08:06:00+00:00"),
            )
            db._connection.execute(
                "UPDATE jobs SET state='running', created_at=?, started_at=? WHERE id='job-c-zero-timeout'",
                (t2, "2026-12-08T08:07:00+00:00"),
            )
            db._connection.execute(
                "UPDATE jobs SET state='running', created_at=?, started_at=? WHERE id='job-d-no-plan'",
                (t3, "2026-12-08T08:11:00+00:00"),
            )
            db._connection.execute(
                "UPDATE jobs SET state='succeeded', finished_at=?, updated_at=? WHERE id='job-done'",
                (t3, t3),
            )
            # Insert attempts for job-b-running out of seq order to ensure latest seq wins.
            steps_json = json.dumps([
                {"title": "Read code", "status": "done"},
                {"title": "Run tests", "status": "in_progress"},
                {"title": "Write report", "status": "pending"},
            ])
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, state, started_at, steps)"
                " VALUES ('job-b-running', 2, 'fallback', 't2', 'codex', 'running', ?, ?)",
                ("2026-12-08T08:09:00+00:00", steps_json),
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, state, started_at)"
                " VALUES ('job-b-running', 1, 'initial', 't1', 'claude', 'failed', ?)",
                ("2026-12-08T08:06:00+00:00",),
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, state, started_at)"
                " VALUES ('job-c-zero-timeout', 1, 'initial', 't1', 'claude', 'running', ?)",
                ("2026-12-08T08:07:00+00:00",),
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, state, started_at)"
                " VALUES ('job-d-no-plan', 1, 'initial', 't1', 'claude', 'running', ?)",
                ("2026-12-08T08:11:00+00:00",),
            )

        class FakeAskRegistry:
            def get_pending(self, job_id: str) -> Any:
                if job_id == "job-b-running":
                    return PendingQuestion(question_id="q-9", text="Keep going?")
                return None

        runtime = SimpleNamespace(database=db, ask_registry=FakeAskRegistry())
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, body, headers = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        assert headers.get("cache-control") == "no-store"
        assert set(body.keys()) == {
            "now",
            "counts",
            "active",
            "recent_failures",
            "coordinator_progress",
        }
        assert body["coordinator_progress"] == []

        now_dt = datetime.fromisoformat(body["now"])
        since_dt = datetime.fromisoformat(body["recent_failures"]["since"])
        assert now_dt.utcoffset() == timedelta(0)
        assert since_dt.utcoffset() == timedelta(0)
        assert now_dt - since_dt == timedelta(hours=24)

        assert body["counts"] == {"running": 3, "queued": 1}
        assert [item["id"] for item in body["active"]] == [
            "job-a-queued",
            "job-b-running",
            "job-c-zero-timeout",
            "job-d-no-plan",
        ]

        expected_active_keys = {
            "id", "state", "agent", "profile", "target", "effective_reasoning", "project_root",
            "repo_root", "branch", "created_at", "started_at", "attempt_seq", "attempt_started_at",
            "timeout_s", "deadline_at", "steps", "pending_question", "title",
        }
        for item in body["active"]:
            assert set(item.keys()) == expected_active_keys

        by_id = {item["id"]: item for item in body["active"]}
        assert by_id["job-a-queued"] == {
            "id": "job-a-queued",
            "state": "queued",
            "agent": "worker",
            "title": "queued prompt",
            "profile": "base",
            "target": "",
            "effective_reasoning": "",
            "project_root": "/repo/one",
            "repo_root": None,
            "branch": None,
            "created_at": t1,
            "started_at": None,
            "attempt_seq": None,
            "attempt_started_at": None,
            "timeout_s": 600,
            "deadline_at": None,
            "steps": None,
            "pending_question": None,
        }
        assert by_id["job-b-running"] == {
            "id": "job-b-running",
            "state": "running",
            "agent": "review",
            "title": "running prompt",
            "profile": "strict",
            "target": "t2",
            "effective_reasoning": "",
            "project_root": "/repo/two",
            "repo_root": None,
            "branch": None,
            "created_at": t2,
            "started_at": "2026-12-08T08:06:00+00:00",
            "attempt_seq": 2,
            "attempt_started_at": "2026-12-08T08:09:00+00:00",
            "timeout_s": 300,
            "deadline_at": "2026-12-08T08:14:00+00:00",
            "steps": {"done": 1, "total": 3, "current": "Run tests"},
            "pending_question": {"question_id": "q-9", "text": "Keep going?", "expires_at": None},
        }
        assert by_id["job-c-zero-timeout"]["timeout_s"] == 0
        assert by_id["job-c-zero-timeout"]["deadline_at"] is None
        assert by_id["job-c-zero-timeout"]["steps"] is None
        assert by_id["job-c-zero-timeout"]["pending_question"] is None
        assert by_id["job-d-no-plan"]["timeout_s"] == 0
        assert by_id["job-d-no-plan"]["deadline_at"] is None

        assert body["recent_failures"]["count"] == 0
        assert body["recent_failures"]["jobs"] == []
        assert_no_forbidden_keys(body)
    finally:
        db.close()


@pytest.mark.asyncio
async def test_overview_recent_failures_window_limit_and_full_count(tmp_path: Any) -> None:
    from datetime import UTC, datetime, timedelta

    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/repo")
        now = datetime.now(UTC)

        # 12 failed jobs inside the last 24 hours (newest is idx=0, oldest inside is idx=11).
        for idx in range(12):
            job_id = f"fail-in-{idx:02d}"
            finished = (now - timedelta(minutes=10 + idx * 30)).isoformat()
            db.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="worker",
                profile="base",
                prompt="p",
                plan_json="{}",
                session=f"s-{idx}",
            )
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET state='failed', failure_kind='transient', finished_at=?, updated_at=? WHERE id=?",
                    (finished, finished, job_id),
                )
                db._connection.execute(
                    "INSERT INTO attempts(job_id, seq, reason, target, state, failure_kind, started_at, finished_at)"
                    " VALUES (?, 1, 'initial', ?, 'failed', 'transient', ?, ?)",
                    (job_id, f"tgt-{idx:02d}", finished, finished),
                )

        # 2 failed jobs outside the 24-hour window.
        for idx, hours in enumerate((25, 48)):
            job_id = f"fail-out-{idx}"
            finished = (now - timedelta(hours=hours)).isoformat()
            db.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="worker",
                profile="base",
                prompt="p",
                plan_json="{}",
                session=f"so-{idx}",
            )
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET state='failed', failure_kind='target_fatal', finished_at=?, updated_at=?"
                    " WHERE id=?",
                    (finished, finished, job_id),
                )
                db._connection.execute(
                    "INSERT INTO attempts(job_id, seq, reason, target, state, failure_kind, started_at, finished_at)"
                    " VALUES (?, 1, 'initial', 'tgt-old', 'failed', 'target_fatal', ?, ?)",
                    (job_id, finished, finished),
                )

        # Recent non-failed terminal jobs must not be counted.
        for job_id, state in (("ok-recent", "succeeded"), ("cancel-recent", "cancelled")):
            finished = (now - timedelta(minutes=5)).isoformat()
            db.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="review",
                profile="base",
                prompt="p",
                plan_json="{}",
                session=job_id,
            )
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET state=?, finished_at=?, updated_at=? WHERE id=?",
                    (state, finished, finished, job_id),
                )

        class EmptyAskRegistry:
            def get_pending(self, job_id: str) -> Any:
                return None

        runtime = SimpleNamespace(database=db, ask_registry=EmptyAskRegistry())
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, body, _ = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        failures = body["recent_failures"]
        assert failures["count"] == 12
        assert len(failures["jobs"]) == 10
        assert [item["id"] for item in failures["jobs"]] == [f"fail-in-{idx:02d}" for idx in range(10)]
        for item in failures["jobs"]:
            assert set(item.keys()) == {
                "id", "agent", "target", "failure_kind", "finished_at", "project_root", "repo_root", "title", "error_head",
            }
        assert failures["jobs"][0]["agent"] == "worker"
        assert failures["jobs"][0]["target"] == "tgt-00"
        assert failures["jobs"][0]["failure_kind"] == "transient"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_overview_rejects_non_loopback_and_returns_503_when_inactive(tmp_path: Any) -> None:
    from refract.store.database import Database

    app_inactive = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, headers = await api_request(app_inactive, "/dashboard/api/overview", method="GET")
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"

    db = Database(tmp_path / "refract.db")
    try:
        runtime = SimpleNamespace(database=db, ask_registry=SimpleNamespace(get_pending=lambda _jid: None))
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, _, _ = await api_request(
            app, "/dashboard/api/overview", method="GET", client_host="192.0.2.10"
        )
        assert status == 403

        status, _, _ = await api_request(
            app, "/dashboard/api/overview", method="GET", headers=(("Host", "example.com"),)
        )
        assert status == 403

        status, body, _ = await api_request(app, "/dashboard/api/overview", method="POST")
        assert status == 404
        assert body["code"] == "not_found"
    finally:
        db.close()


def test_overview_queries_use_existing_indexes_and_exact_24h_boundary(tmp_path: Any) -> None:
    from datetime import UTC, datetime, timedelta

    from refract.api.http.overview import get_overview
    from refract.store.database import Database
    from refract.store.jobs import (
        _ACTIVE_OVERVIEW_SQL,
        _RECENT_FAILURES_COUNT_SQL,
        _RECENT_FAILURES_SQL,
    )

    db = Database(tmp_path / "refract.db")
    try:
        conn = db._connection
        since = "2026-12-07T12:00:00+00:00"
        active_plan = [row["detail"] for row in conn.execute(f"EXPLAIN QUERY PLAN {_ACTIVE_OVERVIEW_SQL}")]
        assert any("jobs_state_idx" in step for step in active_plan), active_plan
        count_plan = [
            row["detail"] for row in conn.execute(f"EXPLAIN QUERY PLAN {_RECENT_FAILURES_COUNT_SQL}", (since,))
        ]
        assert any("jobs_state_finished_idx" in step for step in count_plan), count_plan
        rows_plan = [
            row["detail"] for row in conn.execute(f"EXPLAIN QUERY PLAN {_RECENT_FAILURES_SQL}", (since, 10))
        ]
        assert any("jobs_state_finished_idx" in step for step in rows_plan), rows_plan

        project = db.upsert_project(project_id="p1", root="/repo")
        now = datetime(2026, 12, 8, 12, 0, 0, tzinfo=UTC)
        boundary = now - timedelta(hours=24)
        for job_id, finished in (
            ("at-boundary", boundary.isoformat()),
            ("before-boundary", (boundary - timedelta(microseconds=1)).isoformat()),
        ):
            db.create_job(
                job_id=job_id,
                project_id=project.id,
                agent="worker",
                profile="base",
                prompt="p",
                plan_json="{}",
                session=job_id,
            )
            with conn:
                conn.execute(
                    "UPDATE jobs SET state='failed', failure_kind='transient', finished_at=?, updated_at=? WHERE id=?",
                    (finished, finished, job_id),
                )

        result = get_overview(db, None, now=now)
        assert result["now"] == now.isoformat()
        assert result["recent_failures"]["since"] == boundary.isoformat()
        assert result["recent_failures"]["count"] == 1
        assert [item["id"] for item in result["recent_failures"]["jobs"]] == ["at-boundary"]
    finally:
        db.close()


@pytest.mark.asyncio
async def test_job_detail_attempts_matches_mcp_wait_and_preserves_order_and_types(tmp_path: Any) -> None:
    from refract.api.mcp import tools
    from refract.store.database import Database

    class Asks:
        def get_pending(self, job_id: str) -> None:
            return None

        async def pending(self, job_id: str) -> None:
            return None

    db = Database(tmp_path / "refract.db")
    try:
        project = db.upsert_project(project_id="p1", root="/repo")
        db.create_job(
            job_id="job-multi-attempt",
            project_id=project.id,
            agent="worker",
            profile="base",
            prompt="do work",
            plan_json=json.dumps({"selection": {"targets": ["t1", "t2"], "timeout_s": 600}}),
            session="s1",
        )
        db.create_job(
            job_id="job-no-attempt",
            project_id=project.id,
            agent="advise",
            profile="base",
            prompt="queued",
            plan_json="{}",
            session="s2",
        )
        with db._connection:
            db._connection.execute("UPDATE jobs SET state='succeeded' WHERE id='job-multi-attempt'")
            # Insert seq 2 before seq 1 to verify ordering by seq ascending.
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, failure_kind,"
                " replay_safe, started_at, finished_at, duration_ms, tok_context_used, tok_context_window,"
                " tok_input, tok_output, tok_cache_read, tok_cache_write)"
                " VALUES ('job-multi-attempt', 2, 'fallback', 't2', 'codex', 'gpt-5', 'succeeded', NULL,"
                " 0, '2026-12-08T08:05:00+00:00', '2026-12-08T08:06:00+00:00', 60000,"
                " 1200, 200000, 800, 400, 250, 50)"
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, model, state, failure_kind,"
                " replay_safe, started_at, finished_at, duration_ms)"
                " VALUES ('job-multi-attempt', 1, 'initial', 't1', 'claude', NULL, 'failed', 'transient',"
                " 1, '2026-12-08T08:00:00+00:00', '2026-12-08T08:01:00+00:00', 1500)"
            )

        runtime = SimpleNamespace(database=db, ask_registry=Asks())
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, detail, _ = await api_request(app, "/dashboard/api/jobs/job-multi-attempt", method="GET")
        assert status == 200
        assert "attempts" in detail

        job_view = db.job("job-multi-attempt")
        assert job_view is not None
        mcp_payload = json.loads(await tools._job_response(runtime, job_view, attempts=True))
        # The dashboard adds each attempt's worker session; MCP `wait` leaves it out.
        assert [item.pop("backend_session_id") for item in detail["attempts"]] == [None, None]
        assert all("backend_session_id" not in item for item in mcp_payload["attempts"])
        assert detail["attempts"] == mcp_payload["attempts"]
        assert [item["seq"] for item in detail["attempts"]] == [1, 2]
        assert type(detail["attempts"][0]["replay_safe"]) is bool
        assert detail["attempts"][0]["replay_safe"] is True
        assert type(detail["attempts"][1]["replay_safe"]) is bool
        assert detail["attempts"][1]["replay_safe"] is False

        expected_token_keys = ["context_used", "context_window", "input", "output", "cache_read", "cache_write"]
        assert list(detail["attempts"][0]["tokens"].keys()) == expected_token_keys
        assert detail["attempts"][0]["tokens"] == dict.fromkeys(expected_token_keys)
        assert list(detail["attempts"][1]["tokens"].keys()) == expected_token_keys
        assert detail["attempts"][1]["tokens"] == {
            "context_used": 1200,
            "context_window": 200000,
            "input": 800,
            "output": 400,
            "cache_read": 250,
            "cache_write": 50,
        }
        assert_no_forbidden_keys(detail)

        status_empty, detail_empty, _ = await api_request(app, "/dashboard/api/jobs/job-no-attempt", method="GET")
        assert status_empty == 200
        empty_view = db.job("job-no-attempt")
        assert empty_view is not None
        mcp_empty = json.loads(await tools._job_response(runtime, empty_view, attempts=True))
        assert detail_empty["attempts"] == mcp_empty["attempts"] == []
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_jobs_repo_metadata_options_filter_and_pagination(
    tmp_path: Any, monkeypatch: Any
) -> None:
    import subprocess
    from urllib.parse import quote

    from refract.api.http.repos import REMOVED_WORKTREES_GROUP
    from refract.store.database import Database

    repo_a = tmp_path / "repo-a"
    wt_a = repo_a / ".claude" / "worktrees" / "wt-ui"
    gone_a = repo_a / ".claude" / "worktrees" / "wt-gone"
    repo_b = tmp_path / "repo-b"
    orphan = tmp_path / "orphan-gone"
    repo_a.mkdir()
    wt_a.mkdir(parents=True)
    repo_b.mkdir()

    norm_a = repo_a.resolve().as_posix()
    norm_wt_a = wt_a.resolve().as_posix()
    norm_gone_a = gone_a.resolve().as_posix()
    norm_b = repo_b.resolve().as_posix()
    norm_orphan = orphan.resolve().as_posix()

    db = Database(tmp_path / "refract.db")
    try:
        p_a_main = db.upsert_project(project_id="p-a-main", root=norm_a)
        p_a_wt = db.upsert_project(project_id="p-a-wt", root=norm_wt_a)
        p_a_gone = db.upsert_project(project_id="p-a-gone", root=norm_gone_a)
        p_b = db.upsert_project(project_id="p-b", root=norm_b)
        p_orphan = db.upsert_project(project_id="p-orphan", root=norm_orphan)

        specs = [
            ("job-a1", p_a_main.id, "2026-12-08T10:00:01+00:00"),
            ("job-b1", p_b.id, "2026-12-08T10:00:02+00:00"),
            ("job-a2", p_a_wt.id, "2026-12-08T10:00:03+00:00"),
            ("job-o1", p_orphan.id, "2026-12-08T10:00:04+00:00"),
            ("job-a3", p_a_gone.id, "2026-12-08T10:00:05+00:00"),
            ("job-b2", p_b.id, "2026-12-08T10:00:06+00:00"),
        ]
        for job_id, pid, created_at in specs:
            db.create_job(
                job_id=job_id,
                project_id=pid,
                agent="worker",
                profile="base",
                prompt="p",
                plan_json="{}",
                session="s",
            )
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET created_at=? WHERE id=?",
                    (created_at, job_id),
                )

        def fake_run(argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
            cwd = argv[2]
            if cwd == norm_a:
                stdout = (
                    f"worktree {norm_a}\nHEAD 111\nbranch refs/heads/main\n\n"
                    f"worktree {norm_wt_a}\nHEAD 222\nbranch refs/heads/feat/ui\n"
                )
            elif cwd == norm_b:
                stdout = f"worktree {norm_b}\nHEAD 333\nbranch refs/heads/dev\n"
            else:
                stdout = ""
            return subprocess.CompletedProcess(args=argv, returncode=0 if stdout else 128, stdout=stdout, stderr="")

        state = DashboardState(runtime=SimpleNamespace(database=db))
        monkeypatch.setattr(subprocess, "run", fake_run)
        state.repos.refresh([norm_a, norm_wt_a, norm_gone_a, norm_b, norm_orphan])

        def fail_git(*args: Any, **kwargs: Any) -> Any:
            raise AssertionError("git must never run during a request")

        monkeypatch.setattr(subprocess, "run", fail_git)
        app = Starlette(routes=register_dashboard_routes(state))

        status, body, _ = await api_request(app, "/dashboard/api/jobs?show_removed=1", method="GET")
        assert status == 200
        by_id = {j["id"]: j for j in body["jobs"]}
        assert (by_id["job-a1"]["repo_root"], by_id["job-a1"]["branch"], by_id["job-a1"]["removed"]) == (
            norm_a, "main", False
        )
        assert (by_id["job-a2"]["repo_root"], by_id["job-a2"]["branch"], by_id["job-a2"]["removed"]) == (
            norm_a, "feat/ui", False
        )
        assert (by_id["job-a3"]["repo_root"], by_id["job-a3"]["branch"], by_id["job-a3"]["removed"]) == (
            norm_a, "", True
        )
        assert (by_id["job-b1"]["repo_root"], by_id["job-b1"]["branch"], by_id["job-b1"]["removed"]) == (
            norm_b, "dev", False
        )
        assert (by_id["job-o1"]["repo_root"], by_id["job-o1"]["branch"], by_id["job-o1"]["removed"]) == (
            REMOVED_WORKTREES_GROUP, "", True
        )

        # Default (show_removed off) hides removed worktree jobs and prunes removed options.
        status, default_body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
        assert status == 200
        assert {j["id"] for j in default_body["jobs"]} == {"job-a1", "job-a2", "job-b1", "job-b2"}
        assert default_body["options"]["repos"] == [
            {
                "root": norm_a,
                "worktrees": [
                    {"project_id": p_a_main.id, "root": norm_a, "branch": "main", "removed": False},
                    {"project_id": p_a_wt.id, "root": norm_wt_a, "branch": "feat/ui", "removed": False},
                ],
            },
            {
                "root": norm_b,
                "worktrees": [
                    {"project_id": p_b.id, "root": norm_b, "branch": "dev", "removed": False},
                ],
            },
        ]

        # options.projects keeps its exact shape.
        assert all(set(item.keys()) == {"id", "root"} for item in body["options"]["projects"])
        # options.repos groups worktrees (main first, active next, removed last) and puts sentinel repo last.
        assert body["options"]["repos"] == [
            {
                "root": norm_a,
                "worktrees": [
                    {"project_id": p_a_main.id, "root": norm_a, "branch": "main", "removed": False},
                    {"project_id": p_a_wt.id, "root": norm_wt_a, "branch": "feat/ui", "removed": False},
                    {"project_id": p_a_gone.id, "root": norm_gone_a, "branch": "", "removed": True},
                ],
            },
            {
                "root": norm_b,
                "worktrees": [
                    {"project_id": p_b.id, "root": norm_b, "branch": "dev", "removed": False},
                ],
            },
            {
                "root": REMOVED_WORKTREES_GROUP,
                "worktrees": [
                    {"project_id": p_orphan.id, "root": norm_orphan, "branch": "", "removed": True},
                ],
            },
        ]

        # Filter by repo and paginate across 2 pages (3 Repo A jobs with limit=2 when show_removed=1).
        q_repo_a = quote(norm_a, safe="")
        status, page1, _ = await api_request(
            app, f"/dashboard/api/jobs?repo={q_repo_a}&limit=2&show_removed=1", method="GET"
        )
        assert status == 200
        assert [j["id"] for j in page1["jobs"]] == ["job-a3", "job-a2"]
        assert page1["next_cursor"] is not None

        q_cursor = quote(page1["next_cursor"], safe="")
        status, page2, _ = await api_request(
            app, f"/dashboard/api/jobs?repo={q_repo_a}&limit=2&cursor={q_cursor}&show_removed=1", method="GET"
        )
        assert status == 200
        assert [j["id"] for j in page2["jobs"]] == ["job-a1"]
        assert page2["next_cursor"] is None

        # Filter by sentinel removed-worktrees group requires show_removed=1 to return removed jobs.
        q_removed = quote(REMOVED_WORKTREES_GROUP, safe="")
        status, hidden_removed_page, _ = await api_request(
            app, f"/dashboard/api/jobs?repo={q_removed}", method="GET"
        )
        assert status == 200
        assert hidden_removed_page["jobs"] == []

        status, removed_page, _ = await api_request(
            app, f"/dashboard/api/jobs?repo={q_removed}&show_removed=1", method="GET"
        )
        assert status == 200
        assert [j["id"] for j in removed_page["jobs"]] == ["job-o1"]

        # Unknown repo returns an empty page.
        status, empty_page, _ = await api_request(
            app, "/dashboard/api/jobs?repo=%2Fno%2Fsuch%2Frepo", method="GET"
        )
        assert status == 200
        assert empty_page["jobs"] == []
        assert empty_page["next_cursor"] is None
        assert len(empty_page["options"]["repos"]) == 2

        # Unknown repo still validates cursor.
        status, bad_cursor, _ = await api_request(
            app, "/dashboard/api/jobs?repo=%2Fno%2Fsuch%2Frepo&cursor=not-valid", method="GET"
        )
        assert status == 400
        assert bad_cursor["code"] == "invalid_request"

        # Combining repo and project returns 400 invalid_request.
        status, conflict, _ = await api_request(
            app, f"/dashboard/api/jobs?repo={q_repo_a}&project={p_a_main.id}", method="GET"
        )
        assert status == 400
        assert conflict["code"] == "invalid_request"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_jobs_q_matches_all_seven_fields_case_insensitive_escaped_and_max_length(
    tmp_path: Any,
) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        p1 = db.upsert_project(project_id="p1", root="/alpha_root/service")
        p2 = db.upsert_project(project_id="p2", root="/beta/other")

        db.create_job(
            job_id="job-id-uniq",
            project_id=p1.id,
            agent="agent-one",
            profile="prof-fast",
            prompt="p1",
            plan_json="{}",
            session="sess-one",
        )
        db.create_job(
            job_id="job-other",
            project_id=p2.id,
            agent="agent-two",
            profile="prof-slow",
            prompt="p2",
            plan_json="{}",
            session="sess-two",
        )
        with db._connection:
            db._connection.execute("UPDATE jobs SET state='failed' WHERE id='job-id-uniq'")
            db._connection.execute("UPDATE jobs SET state='succeeded' WHERE id='job-other'")
        _attempt(db, "job-id-uniq", "tgt-primary")
        _attempt(db, "job-other", "tgt-backup")

        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(database=db))))

        # Matches job-id-uniq across all 7 fields (case-insensitively).
        for term in (
            "ID-UNIQ",
            "ALPHA_ROOT",
            "FAILED",
            "AGENT-ONE",
            "PROF-FAST",
            "TGT-PRIMARY",
            "SESS-ONE",
        ):
            status, body, _ = await api_request(app, f"/dashboard/api/jobs?q={term}", method="GET")
            assert status == 200, term
            assert [j["id"] for j in body["jobs"]] == ["job-id-uniq"], term

        # Underscore in q is escaped, not treated as a wildcard.
        status, body, _ = await api_request(app, "/dashboard/api/jobs?q=alphaXroot", method="GET")
        assert status == 200
        assert body["jobs"] == []

        # Combining q with another filter preserves AND precedence over the OR search group.
        status, body, _ = await api_request(
            app, "/dashboard/api/jobs?state=succeeded&q=AGENT-ONE", method="GET"
        )
        assert status == 200
        assert body["jobs"] == []

        # Maximum q length is 200 characters; 201 returns 400 invalid_request.
        status, body, _ = await api_request(app, f"/dashboard/api/jobs?q={'a' * 200}", method="GET")
        assert status == 200
        assert body["jobs"] == []

        status, body, _ = await api_request(app, f"/dashboard/api/jobs?q={'a' * 201}", method="GET")
        assert status == 400
        assert body["code"] == "invalid_request"
    finally:
        db.close()


def test_store_job_summaries_project_ids_empty_and_q_length_validation(tmp_path: Any) -> None:
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        p1 = db.upsert_project(project_id="p1", root="/r1")
        p2 = db.upsert_project(project_id="p2", root="/r2")
        p3 = db.upsert_project(project_id="p3", root="/r3")
        for idx, pid in enumerate((p1.id, p2.id, p3.id)):
            db.create_job(
                job_id=f"j-{idx}",
                project_id=pid,
                agent="worker",
                profile="base",
                prompt="p",
                plan_json="{}",
                session="s",
            )

        rows, next_cursor = db.job_summaries(project_ids=[])
        assert rows == []
        assert next_cursor is None

        rows, _ = db.job_summaries(project_ids=[p1.id, p3.id])
        assert {r["id"] for r in rows} == {"j-0", "j-2"}

        with pytest.raises(ValueError, match="200"):
            db.job_summaries(q="x" * 201)
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_jobs_request_path_makes_no_filesystem_calls(
    tmp_path: Any, monkeypatch: Any
) -> None:
    import subprocess
    from pathlib import Path
    from urllib.parse import quote

    from refract.store.database import Database

    repo = tmp_path / "repo"
    wt = repo / ".claude" / "worktrees" / "wt1"
    wt.mkdir(parents=True)
    norm_repo = repo.resolve().as_posix()
    norm_wt = wt.resolve().as_posix()
    raw_repo = f"{norm_repo}/."

    db = Database(tmp_path / "refract.db")
    try:
        p_main = db.upsert_project(project_id="p-main", root=raw_repo)
        p_wt = db.upsert_project(project_id="p-wt", root=norm_wt)
        db.create_job(
            job_id="j-main",
            project_id=p_main.id,
            agent="worker",
            profile="base",
            prompt="p",
            plan_json="{}",
            session="s",
        )
        db.create_job(
            job_id="j-wt",
            project_id=p_wt.id,
            agent="worker",
            profile="base",
            prompt="p",
            plan_json="{}",
            session="s",
        )

        porcelain = (
            f"worktree {norm_repo}\nHEAD 111\nbranch refs/heads/main\n\n"
            f"worktree {norm_wt}\nHEAD 222\nbranch refs/heads/feat/no-fs\n"
        )
        monkeypatch.setattr(
            subprocess,
            "run",
            lambda argv, **kwargs: subprocess.CompletedProcess(
                args=argv, returncode=0, stdout=porcelain, stderr=""
            ),
        )

        state = DashboardState(runtime=SimpleNamespace(database=db))
        state.repos.refresh([raw_repo, norm_wt])

        def fail_fs(*args: Any, **kwargs: Any) -> Any:
            raise AssertionError("Request path must not call Path.resolve or Path.exists")

        app = Starlette(routes=register_dashboard_routes(state))
        q_repo = quote(norm_repo, safe="")

        with monkeypatch.context() as mp:
            mp.setattr(Path, "resolve", fail_fs)
            mp.setattr(Path, "exists", fail_fs)
            mp.setattr(subprocess, "run", fail_fs)
            status, body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
            filtered_status, filtered, _ = await api_request(
                app, f"/dashboard/api/jobs?repo={q_repo}", method="GET"
            )

        assert status == 200
        by_id = {j["id"]: j for j in body["jobs"]}
        assert by_id["j-main"]["repo_root"] == norm_repo
        assert by_id["j-main"]["branch"] == "main"
        assert by_id["j-wt"]["repo_root"] == norm_repo
        assert by_id["j-wt"]["branch"] == "feat/no-fs"

        assert filtered_status == 200
        assert {j["id"] for j in filtered["jobs"]} == {"j-main", "j-wt"}
    finally:
        db.close()


@pytest.mark.asyncio
async def test_get_update_returns_update_no_update_and_disabled_states(
    tmp_path: Any,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from refract import updater

    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")

    runtime = SimpleNamespace(config=SimpleNamespace(home=home))
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    # No cache file -> no update
    status, body, headers = await api_request(app, "/dashboard/api/update", method="GET")
    assert status == 200
    assert body == {"update_available": False, "latest_version": None}
    assert headers.get("cache-control") == "no-store"

    # Cached version equal to installed -> no update
    updater.write_cache(
        home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": 1e12, "latest_version": "2.5.0", "update_available": False},
    )
    status, body, headers = await api_request(app, "/dashboard/api/update", method="GET")
    assert status == 200
    assert body == {"update_available": False, "latest_version": None}
    assert headers.get("cache-control") == "no-store"

    # Invalid cached version -> rejected, never returned
    updater.write_cache(
        home / updater.CACHE_NAME,
        {
            "schema": 1,
            "checked_at": 1e12,
            "latest_version": "9.9.9; rm -rf /",
            "update_available": True,
        },
    )
    status, body, headers = await api_request(app, "/dashboard/api/update", method="GET")
    assert status == 200
    assert body == {"update_available": False, "latest_version": None}
    assert headers.get("cache-control") == "no-store"

    # Valid newer version -> update available
    updater.write_cache(
        home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": 1e12, "latest_version": "2.6.0", "update_available": True},
    )
    status, body, headers = await api_request(app, "/dashboard/api/update", method="GET")
    assert status == 200
    assert body == {"update_available": True, "latest_version": "2.6.0"}
    assert headers.get("cache-control") == "no-store"

    # Opt-out via REFRACT_NO_UPDATE_CHECK -> disabled even when newer cache exists
    for opt_out in ("1", "true", "YES"):
        monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", opt_out)
        status, body, headers = await api_request(app, "/dashboard/api/update", method="GET")
        assert status == 200, opt_out
        assert body == {"update_available": False, "latest_version": None}, opt_out
        assert headers.get("cache-control") == "no-store", opt_out


@pytest.mark.asyncio
async def test_get_update_rejects_non_loopback_foreign_host_wrong_method_and_inactive_runtime(
    tmp_path: Any,
) -> None:
    runtime = SimpleNamespace(config=SimpleNamespace(home=tmp_path / "home"))
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

    status, body, _ = await api_request(
        app, "/dashboard/api/update", method="GET", client_host="192.0.2.10"
    )
    assert status == 403
    assert body["code"] == "forbidden"

    status, body, _ = await api_request(
        app, "/dashboard/api/update", method="GET", headers=(("Host", "example.com"),)
    )
    assert status == 403
    assert body["code"] == "forbidden"

    status, body, _ = await api_request(app, "/dashboard/api/update", method="POST")
    assert status == 404
    assert body["code"] == "not_found"

    inactive_app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, headers = await api_request(inactive_app, "/dashboard/api/update", method="GET")
    assert status == 503
    assert body["code"] == "runtime_unavailable"
    assert headers.get("cache-control") == "no-store"


@pytest.mark.asyncio
async def test_get_jobs_show_dismissed_and_show_removed_pagination_and_isolation(tmp_path: Any) -> None:
    from urllib.parse import quote

    from refract.api.http.overview import get_overview
    from refract.api.http.repos import RepoInfo
    from refract.api.mcp import tools
    from refract.store.database import Database

    db = Database(tmp_path / "refract.db")
    try:
        p_active = db.upsert_project(project_id="p-active", root="/repos/active")
        p_removed = db.upsert_project(project_id="p-removed", root="/repos/gone")
        p_unmapped = db.upsert_project(project_id="p-unmapped", root="/repos/unmapped")

        # Newer hidden jobs precede older visible jobs so LIMIT + 1 must filter in SQL first.
        specs = [
            ("j1-vis", p_active.id, "succeeded", 0, "2026-12-08T10:00:01+00:00"),
            ("j2-unmapped", p_unmapped.id, "failed", 0, "2026-12-08T10:00:02+00:00"),
            ("j3-vis", p_active.id, "failed", 0, "2026-12-08T10:00:03+00:00"),
            ("j4-dismissed", p_active.id, "failed", 1, "2026-12-08T10:00:04+00:00"),
            ("j5-removed", p_removed.id, "failed", 0, "2026-12-08T10:00:05+00:00"),
            ("j6-dismissed", p_active.id, "cancelled", 1, "2026-12-08T10:00:06+00:00"),
        ]
        for job_id, pid, state, dismissed, ts in specs:
            db.create_job(
                job_id=job_id,
                project_id=pid,
                agent="advise",
                profile="balanced",
                prompt="p",
                plan_json="{}",
                session="s",
            )
            with db._connection:
                db._connection.execute(
                    "UPDATE jobs SET state=?, dismissed=?, created_at=?, finished_at=?, updated_at=? WHERE id=?",
                    (state, dismissed, ts, ts, ts, job_id),
                )

        state = DashboardState(runtime=SimpleNamespace(database=db, ask_registry=None))
        state.repos._entries = {
            "/repos/active": RepoInfo(repo_root="/repos/active", branch="main", removed=False),
            "/repos/gone": RepoInfo(repo_root="Removed worktrees", branch="", removed=True),
        }
        app = Starlette(routes=register_dashboard_routes(state))

        # Default: both filters off -> full first page of 2 visible jobs (j3-vis, j2-unmapped), next_cursor -> j1-vis.
        status, page1, _ = await api_request(app, "/dashboard/api/jobs?limit=2", method="GET")
        assert status == 200
        assert [j["id"] for j in page1["jobs"]] == ["j3-vis", "j2-unmapped"]
        assert [j["dismissed"] for j in page1["jobs"]] == [False, False]
        assert page1["next_cursor"] is not None

        q_cursor = quote(page1["next_cursor"], safe="")
        status, page2, _ = await api_request(app, f"/dashboard/api/jobs?limit=2&cursor={q_cursor}", method="GET")
        assert status == 200
        assert [j["id"] for j in page2["jobs"]] == ["j1-vis"]
        assert page2["next_cursor"] is None

        # Non-"1" values keep filters off.
        for param in ("show_dismissed=0", "show_dismissed=true", "show_removed=0", "show_removed=yes"):
            status, non_one, _ = await api_request(app, f"/dashboard/api/jobs?{param}", method="GET")
            assert status == 200
            assert [j["id"] for j in non_one["jobs"]] == ["j3-vis", "j2-unmapped", "j1-vis"]

        # show_dismissed=1 shows dismissed jobs (still omits removed worktree).
        status, with_dismissed, _ = await api_request(app, "/dashboard/api/jobs?show_dismissed=1", method="GET")
        assert status == 200
        assert [j["id"] for j in with_dismissed["jobs"]] == [
            "j6-dismissed", "j4-dismissed", "j3-vis", "j2-unmapped", "j1-vis",
        ]
        assert {j["id"]: j["dismissed"] for j in with_dismissed["jobs"]} == {
            "j6-dismissed": True,
            "j4-dismissed": True,
            "j3-vis": False,
            "j2-unmapped": False,
            "j1-vis": False,
        }

        # show_removed=1 shows removed worktree job (still omits dismissed).
        status, with_removed, _ = await api_request(app, "/dashboard/api/jobs?show_removed=1", method="GET")
        assert status == 200
        assert [j["id"] for j in with_removed["jobs"]] == ["j5-removed", "j3-vis", "j2-unmapped", "j1-vis"]

        # Both on -> all 6 jobs.
        status, with_both, _ = await api_request(
            app, "/dashboard/api/jobs?show_dismissed=1&show_removed=1", method="GET"
        )
        assert status == 200
        assert len(with_both["jobs"]) == 6

        # Job detail still returns dismissed jobs and removed-worktree jobs.
        class NoAsk:
            def get_pending(self, _job_id: str) -> None:
                return None

            async def pending(self, _job_id: str) -> None:
                return None

        detail_state = DashboardState(runtime=SimpleNamespace(database=db, ask_registry=NoAsk()), repos=state.repos)
        detail_app = Starlette(routes=register_dashboard_routes(detail_state))
        status, d_dismissed, _ = await api_request(detail_app, "/dashboard/api/jobs/j6-dismissed", method="GET")
        assert status == 200
        assert d_dismissed["dismissed"] is True

        status, d_removed, _ = await api_request(detail_app, "/dashboard/api/jobs/j5-removed", method="GET")
        assert status == 200
        assert d_removed["dismissed"] is False

        # MCP payloads have no dismissed key; overview recent_failures omits dismissed failed jobs.
        job_view = db.job("j4-dismissed")
        assert job_view is not None
        mcp_payload = json.loads(await tools._job_response(SimpleNamespace(database=db, ask_registry=NoAsk()), job_view))
        assert "dismissed" not in mcp_payload
        assert "dismissed" not in mcp_payload["job"]

        from datetime import UTC, datetime

        overview = get_overview(db, None, now=datetime(2026, 12, 8, 12, 0, 0, tzinfo=UTC))
        assert overview["recent_failures"]["count"] == 3
        assert "j4-dismissed" not in [item["id"] for item in overview["recent_failures"]["jobs"]]

        db.create_job(
            job_id="j7-active",
            project_id=p_active.id,
            agent="advise",
            profile="balanced",
            prompt="active",
            plan_json="{}",
            session="s",
        )
        home = tmp_path / "mcp-home"
        home.mkdir()
        catalog = SimpleNamespace(home=home, default_profile="balanced", profiles={"balanced": {}}, profile_issues={})
        mcp_runtime = SimpleNamespace(
            database=db,
            ask_registry=NoAsk(),
            resolve_project=lambda _path: p_active,
            catalogs=SimpleNamespace(for_root=lambda _root: catalog),
        )
        mcp_ctx = SimpleNamespace(
            request_id="req-list",
            request_context=SimpleNamespace(lifespan_context=mcp_runtime, request_id="req-list", params={}),
        )
        list_payload = json.loads(await tools.list_jobs("/repos/active", mcp_ctx))
        assert [entry["id"] for entry in list_payload["active"]] == ["j7-active"]
        assert {entry["id"] for entry in list_payload["recent"]} == {"j6-dismissed", "j4-dismissed", "j3-vis", "j1-vis"}
        assert all("dismissed" not in entry for entry in list_payload["active"])
        assert all("dismissed" not in entry for entry in list_payload["recent"])
    finally:
        db.close()


@pytest.mark.asyncio
async def test_effective_reasoning_across_jobs_overview_and_detail(tmp_path: Any) -> None:
    from refract.store.database import Database

    class EmptyAskRegistry:
        def get_pending(self, _job_id: str) -> None:
            return None

    db = Database(tmp_path / "refract.db")
    try:
        proj = db.upsert_project(project_id="p1", root="/repo/one")
        # 1. Queued job with no attempt and an override in plan_json.
        db.create_job(
            job_id="j-queued",
            project_id=proj.id,
            agent="advise",
            profile="base",
            prompt="queued",
            plan_json=json.dumps({"selection": {"targets": ["t1"], "reasoning": "low"}}),
            session="s1",
        )
        # 2. Running job whose latest attempt reasoning ("high") differs from plan override ("low").
        db.create_job(
            job_id="j-running",
            project_id=proj.id,
            agent="worker",
            profile="base",
            prompt="running",
            plan_json=json.dumps({"selection": {"targets": ["t1", "t2"], "reasoning": "low"}}),
            session="s2",
        )
        # 3. Terminal job with no plan override whose attempt used target default reasoning ("medium").
        db.create_job(
            job_id="j-done",
            project_id=proj.id,
            agent="worker",
            profile="base",
            prompt="done",
            plan_json=json.dumps({"selection": {"targets": ["t1"]}}),
            session="s3",
        )
        with db._connection:
            db._connection.execute(
                "UPDATE jobs SET state='running', started_at='2026-12-08T09:00:00+00:00' WHERE id='j-running'"
            )
            db._connection.execute(
                "UPDATE jobs SET state='succeeded', finished_at='2026-12-08T09:05:00+00:00' WHERE id='j-done'"
            )
            # Insert attempts out of seq order to ensure latest seq determines effective_reasoning.
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, reasoning, state, started_at)"
                " VALUES ('j-running', 2, 'fallback', 't2', 'codex', 'high', 'running', '2026-12-08T09:02:00+00:00')"
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, reasoning, state, started_at)"
                " VALUES ('j-running', 1, 'initial', 't1', 'claude', 'xhigh', 'failed', '2026-12-08T09:00:00+00:00')"
            )
            db._connection.execute(
                "INSERT INTO attempts(job_id, seq, reason, target, backend, reasoning, state, started_at)"
                " VALUES ('j-done', 1, 'initial', 't1', 'claude', 'medium', 'succeeded', '2026-12-08T09:03:00+00:00')"
            )

        runtime = SimpleNamespace(database=db, ask_registry=EmptyAskRegistry())
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))

        status, jobs_body, _ = await api_request(app, "/dashboard/api/jobs", method="GET")
        assert status == 200
        by_id_list = {item["id"]: item for item in jobs_body["jobs"]}
        assert by_id_list["j-queued"]["effective_reasoning"] == ""
        assert by_id_list["j-running"]["effective_reasoning"] == "high"
        assert by_id_list["j-done"]["effective_reasoning"] == "medium"

        status, overview_body, _ = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        by_id_overview = {item["id"]: item for item in overview_body["active"]}
        assert by_id_overview["j-queued"]["effective_reasoning"] == ""
        assert by_id_overview["j-running"]["effective_reasoning"] == "high"

        for job_id, expected_override, expected_effective in (
            ("j-queued", "low", ""),
            ("j-running", "low", "high"),
            ("j-done", "", "medium"),
        ):
            status, detail_body, _ = await api_request(app, f"/dashboard/api/jobs/{job_id}", method="GET")
            assert status == 200
            assert detail_body["reasoning"] == expected_override
            assert detail_body["effective_reasoning"] == expected_effective
    finally:
        db.close()


@pytest.mark.asyncio
async def test_overview_includes_coordinator_progress_ordered_newest_first_and_sse_emits_progress(
    tmp_path: Any, monkeypatch: pytest.MonkeyPatch
) -> None:
    from datetime import UTC, datetime, timedelta

    from refract.api.http.events import event_stream
    from refract.api.http.overview import get_overview
    from refract.scheduling.progress import ProgressBoard
    from refract.store.database import Database
    from tests.orchestration_helpers import repository
    from tests.test_server import _connected_client

    root = repository(tmp_path)
    async with _connected_client(tmp_path, monkeypatch) as (client, runtime):
        app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
        with runtime.hub.subscribe() as sub:
            stream = event_stream(sub, lambda: runtime.closing, keepalive_s=1.0)
            connected = await anext(stream)
            assert connected == ": connected\n\n"

            response = await client.call_tool(
                "publish_progress",
                {
                    "path": str(root),
                    "title": "Phase 3",
                    "steps": [
                        {"title": "Step 1", "status": "done"},
                        {"title": "Step 2", "status": "in_progress"},
                    ],
                },
            )
            assert not response.is_error
            frame = await anext(stream)
            assert json.loads(frame.removeprefix("data: ").strip()) == {
                "job_id": "",
                "kind": "progress",
            }
            await stream.aclose()

        status, body, _ = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        assert len(body["coordinator_progress"]) == 1
        snap = body["coordinator_progress"][0]
        assert snap["repo_root"] == root.resolve().as_posix()
        assert snap["title"] == "Phase 3"
        assert snap["finished_at"] is None

    db = Database(tmp_path / "order.db")
    try:
        board = ProgressBoard()
        board.publish("/repo/older", "Older", [{"title": "A", "status": "in_progress"}], now=100.0)
        board.publish("/repo/newer", "Newer", [{"title": "B", "status": "done"}], now=200.0)
        board.publish("/repo/expired", "Old done", [{"title": "C", "status": "done"}], now=50.0)

        overview = get_overview(
            db,
            None,
            now=datetime(1970, 1, 1, tzinfo=UTC) + timedelta(seconds=660.0),
            progress_board=board,
        )
        assert [item["repo_root"] for item in overview["coordinator_progress"]] == [
            "/repo/newer",
            "/repo/older",
        ]
    finally:
        db.close()


@pytest.mark.asyncio
async def test_overview_annotates_coordinator_progress_branch_and_signals_once_without_subprocess(
    tmp_path: Any, monkeypatch: pytest.MonkeyPatch
) -> None:
    import subprocess
    import time
    from types import SimpleNamespace

    from refract.api.http.overview import get_overview
    from refract.api.http.repos import RepoInfo, RepoMap
    from refract.scheduling.progress import ProgressBoard
    from refract.store.database import Database

    def fail_subprocess(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("subprocess.run must never be called during overview requests")

    monkeypatch.setattr(subprocess, "run", fail_subprocess)

    db = Database(tmp_path / "branch.db")
    try:
        base_ts = time.time()
        board = ProgressBoard()
        board.publish("/repo/mapped", "Run A", [{"title": "Step 1", "status": "in_progress"}], now=base_ts - 30.0)
        board.publish("/repo/detached", "Run B", [{"title": "Step 1", "status": "in_progress"}], now=base_ts - 20.0)
        board.publish("/repo/unmapped-1", "Run C", [{"title": "Step 1", "status": "in_progress"}], now=base_ts - 10.0)
        board.publish("/repo/unmapped-2", "Run D", [{"title": "Step 1", "status": "done"}], now=base_ts - 5.0)

        repos = RepoMap()
        repos._entries = {
            "/repo/mapped": RepoInfo(repo_root="/repo/mapped", branch="feat/progress", removed=False),
            "/repo/detached": RepoInfo(repo_root="/repo/detached", branch="", removed=False),
        }

        class SpyRefresher:
            def __init__(self) -> None:
                self.signals = 0

            def signal(self) -> None:
                self.signals += 1

        refresher = SpyRefresher()
        dashboard_state = DashboardState(
            runtime=SimpleNamespace(
                database=db,
                ask_registry=None,
                progress_board=board,
            ),
            repos=repos,
            repo_refresher=refresher,  # type: ignore[arg-type]
        )
        app = Starlette(routes=register_dashboard_routes(dashboard_state))

        status, body, _ = await api_request(app, "/dashboard/api/overview", method="GET")
        assert status == 200
        by_root = {item["repo_root"]: item for item in body["coordinator_progress"]}
        assert by_root["/repo/mapped"]["branch"] == "feat/progress"
        assert by_root["/repo/detached"]["branch"] is None
        assert by_root["/repo/unmapped-1"]["branch"] is None
        assert by_root["/repo/unmapped-2"]["branch"] is None
        # Two unmapped roots in one request trigger at most one refresh signal.
        assert refresher.signals == 1

        # Detached HEAD + mapped root only -> branch is null for detached, no refresh signal.
        board_mapped = ProgressBoard()
        board_mapped.publish("/repo/mapped", "Run A", [{"title": "Step 1", "status": "in_progress"}], now=base_ts - 30.0)
        board_mapped.publish("/repo/detached", "Run B", [{"title": "Step 1", "status": "in_progress"}], now=base_ts - 20.0)
        direct_calls = 0

        def on_unmapped() -> None:
            nonlocal direct_calls
            direct_calls += 1

        overview_mapped = get_overview(
            db,
            None,
            progress_board=board_mapped,
            repos=repos,
            on_unmapped=on_unmapped,
        )
        by_root_mapped = {item["repo_root"]: item for item in overview_mapped["coordinator_progress"]}
        assert by_root_mapped["/repo/mapped"]["branch"] == "feat/progress"
        assert by_root_mapped["/repo/detached"]["branch"] is None
        assert direct_calls == 0

        # When repos is None, branch is None and on_unmapped is not triggered.
        overview_no_repos = get_overview(
            db,
            None,
            progress_board=board_mapped,
            repos=None,
            on_unmapped=on_unmapped,
        )
        assert all(item["branch"] is None for item in overview_no_repos["coordinator_progress"])
        assert direct_calls == 0
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_progress_close_validates_body_and_reports_outcome() -> None:
    calls: list[tuple[str, str]] = []

    def close_progress(root: str, updated_at: str) -> bool:
        calls.append((root, updated_at))
        return updated_at == "2026-12-15T00:00:00+00:00"

    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=SimpleNamespace(close_progress=close_progress))))
    path = "/dashboard/api/progress/close"

    status, body, headers = await api_request(
        app,
        path,
        headers=valid_headers(),
        body=json.dumps({"repo_root": "/work/a", "updated_at": "2026-12-15T00:00:00+00:00"}).encode(),
    )
    assert status == 200
    assert body == {"closed": True}
    assert headers.get("cache-control") == "no-store"

    status, body, _ = await api_request(
        app,
        path,
        headers=valid_headers(),
        body=json.dumps({"repo_root": "/work/a", "updated_at": "2026-12-14T00:00:00+00:00"}).encode(),
    )
    assert status == 200
    assert body == {"closed": False}
    assert calls == [
        ("/work/a", "2026-12-15T00:00:00+00:00"),
        ("/work/a", "2026-12-14T00:00:00+00:00"),
    ]

    for raw_body in (
        b"{}",
        b'{"repo_root": "/work/a"}',
        b'{"updated_at": "x"}',
        b'{"repo_root": " ", "updated_at": "x"}',
        b'{"repo_root": "/work/a", "updated_at": ""}',
        b'{"repo_root": 1, "updated_at": "x"}',
        b'{"repo_root": "/work/a", "updated_at": "x", "extra": 1}',
        b"[]",
    ):
        status, body, _ = await api_request(app, path, headers=valid_headers(), body=raw_body)
        assert status == 400
        assert body["code"] == "invalid_request"

    status, body, _ = await api_request(
        app,
        path,
        headers=((DASHBOARD_HEADER, DASHBOARD_HEADER_VALUE), ("Content-Type", "application/json")),
        body=json.dumps({"repo_root": "/work/a", "updated_at": "x"}).encode(),
    )
    assert status == 403
    assert body["code"] == "csrf_rejected"
    assert len(calls) == 2

    inactive = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, _ = await api_request(
        inactive,
        path,
        headers=valid_headers(),
        body=json.dumps({"repo_root": "/work/a", "updated_at": "x"}).encode(),
    )
    assert status == 503
    assert body["code"] == "runtime_unavailable"


def test_overview_maps_active_jobs_and_progress_to_repositories_with_one_signal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess
    import time

    from refract.api.http.overview import get_overview
    from refract.api.http.repos import RepoInfo, RepoMap
    from refract.scheduling.progress import ProgressBoard

    def fail_subprocess(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("subprocess.run must never be called during overview requests")

    monkeypatch.setattr(subprocess, "run", fail_subprocess)

    def job_row(job_id: str, project_root: str) -> dict[str, Any]:
        return {
            "id": job_id,
            "state": "running",
            "agent": "worker",
            "profile": None,
            "target": "codex",
            "effective_reasoning": None,
            "project_root": project_root,
            "created_at": "2026-12-18T00:00:00+00:00",
            "started_at": "2026-12-18T00:00:01+00:00",
            "attempt_seq": 1,
            "attempt_started_at": "2026-12-18T00:00:01+00:00",
            "timeout_s": 0,
            "steps": None,
        }

    class StubDatabase:
        def __init__(self, rows: list[dict[str, Any]]) -> None:
            self.rows = rows

        def active_overview_jobs(self) -> list[dict[str, Any]]:
            return self.rows

        def recent_failures(self, since: str, *, limit: int) -> tuple[int, list[dict[str, Any]]]:
            return 0, []

    repos = RepoMap()
    repos._entries = {
        "/repo": RepoInfo(repo_root="/repo", branch="main", removed=False),
        "/repo/.worktrees/plan-phase-05": RepoInfo(
            repo_root="/repo", branch="refract/plan/phase-05", removed=False
        ),
    }
    base_ts = time.time()
    board = ProgressBoard()
    board.publish("/repo", "Plan", [{"title": "Phase 5", "status": "in_progress"}], now=base_ts - 20.0)
    board.publish("/elsewhere", "Other", [{"title": "Step", "status": "in_progress"}], now=base_ts - 10.0)

    db = StubDatabase([
        job_row("j-worktree", "/repo/.worktrees/plan-phase-05"),
        job_row("j-main", "/repo"),
        job_row("j-unmapped", "/unmapped"),
    ])
    signals = 0

    def on_unmapped() -> None:
        nonlocal signals
        signals += 1

    overview = get_overview(db, None, progress_board=board, repos=repos, on_unmapped=on_unmapped)
    jobs = {job["id"]: job for job in overview["active"]}
    assert (jobs["j-worktree"]["repo_root"], jobs["j-worktree"]["branch"]) == ("/repo", "refract/plan/phase-05")
    assert jobs["j-worktree"]["project_root"] == "/repo/.worktrees/plan-phase-05"
    assert (jobs["j-main"]["repo_root"], jobs["j-main"]["branch"]) == ("/repo", "main")
    assert (jobs["j-unmapped"]["repo_root"], jobs["j-unmapped"]["branch"]) == (None, None)
    cards = {item["repo_root"]: item for item in overview["coordinator_progress"]}
    assert cards["/repo"]["main_repo_root"] == "/repo"
    assert cards["/repo"]["branch"] == "main"
    assert cards["/elsewhere"]["main_repo_root"] is None
    # An unmapped job and an unmapped snapshot in one call signal once.
    assert signals == 1

    # Only an unmapped job also signals once.
    signals = 0
    get_overview(StubDatabase([job_row("j-unmapped", "/unmapped")]), None, repos=repos, on_unmapped=on_unmapped)
    assert signals == 1

    # Without a RepoMap every repository field is null and nothing signals.
    signals = 0
    no_repos = get_overview(db, None, progress_board=board, repos=None, on_unmapped=on_unmapped)
    assert all(job["repo_root"] is None and job["branch"] is None for job in no_repos["active"])
    assert all(item["main_repo_root"] is None for item in no_repos["coordinator_progress"])
    assert signals == 0



def test_overview_pending_question_expires_at_is_now_plus_the_registry_deadline() -> None:
    from datetime import UTC, datetime
    from types import SimpleNamespace

    from refract.api.http.overview import _pending_question

    now = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)
    with_deadline = SimpleNamespace(get_pending=lambda _job: SimpleNamespace(question_id="q-1", text="Go?", expires_in_s=90.0))
    without = SimpleNamespace(get_pending=lambda _job: SimpleNamespace(question_id="q-2", text="Stop?", expires_in_s=None))
    assert _pending_question(with_deadline, "j", now) == {"question_id": "q-1", "text": "Go?", "expires_at": "2026-01-02T03:05:35+00:00"}
    assert _pending_question(without, "j", now) == {"question_id": "q-2", "text": "Stop?", "expires_at": None}
    assert _pending_question(None, "j", now) is None


# ---- black-box helpers and tests: the daemon of tests/contract/conftest.py (Python, or REFRACT_BIN) ----------------------

BB_PHASES = [
    {"number": 1, "title": "One", "files": ["a.txt"], "depends_on": []},
    {"number": 2, "title": "Two", "files": ["b.txt"], "depends_on": []},
]


async def bb_call(session: Any, name: str, arguments: dict[str, Any], *, error: bool = False) -> dict[str, Any]:
    """Call an MCP tool of the daemon and parse its JSON. A tool error fails the test unless error is True."""
    response = await session.call_tool(name, arguments)
    payload = json.loads(response.content[0].text)
    assert bool(response.is_error) is error, payload
    return payload


def bb_project(tmp_path: Any) -> Any:
    """A plain project directory with the file of phase 1."""
    root = tmp_path / "project"
    root.mkdir()
    (root / "a.txt").write_text("one\n", encoding="utf-8")
    return root


def bb_browser_headers(daemon: Any) -> dict[str, str]:
    """The headers of a dashboard page POST: the same origin and the dashboard header."""
    return {
        "Origin": f"http://127.0.0.1:{daemon.port}",
        DASHBOARD_HEADER: DASHBOARD_HEADER_VALUE,
        "Content-Type": "application/json",
    }


async def bb_seed_board(session: Any, root: Any, slug: str = "wave") -> dict[str, Any]:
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


async def bb_open_host_job(daemon: Any, session: Any, root: Any, slug: str = "wave", phase: int = 1) -> tuple[str, str]:
    """Open a host job on a phase and return its ID and its token, which sits in the token file of the daemon."""
    opened = await bb_call(session, "open_host_job", {
        "path": str(root), "session": slug, "phase": phase, "agent": "worker", "model": "sonnet", "prompt": "go",
    })
    job_id = opened["job"]["id"]
    token = (daemon.home / "host-tokens" / job_id).read_text(encoding="utf-8").strip()
    return job_id, token


def bb_worker_post(daemon: Any, route: str, payload: Any, **kwargs: Any) -> Any:
    """A POST of a worker: a JSON body and no browser headers."""
    return daemon.http_request("POST", route, body=payload, **kwargs)


def bb_ask_token(daemon: Any) -> str:
    return str(json.loads((daemon.home / "daemon.json").read_text(encoding="utf-8"))["ask_token"])


@pytest.mark.asyncio
async def test_daemon_stats_has_the_default_window_shape_and_validates_its_query(daemon: Any) -> None:
    response = daemon.http_request("GET", "/dashboard/api/stats")
    assert response.status == 200
    assert response.headers["cache-control"] == "no-store"
    body = response.json()
    assert set(body) == {"days", "bucket_s", "series", "work_delegated", "failover_saves", "new_sessions", "tokens"}
    assert (body["days"], body["bucket_s"]) == (7, 21600)
    starts = [entry["start_s"] for entry in body["series"]]
    assert len(starts) in {28, 29} and starts == sorted(starts)
    assert all(later - earlier == 21600 for earlier, later in pairwise(starts))
    assert all(entry["new_sessions_unknown"] == 0 and entry["jobs_finished_by_state"] == {} for entry in body["series"])
    assert body["work_delegated"]["by_state"] == {} and body["work_delegated"]["breakdown"] == []
    assert body["new_sessions"] == {"total": 0, "unknown_attempts": 0, "by_target": [], "by_agent": {}, "by_project": {}}
    assert body["tokens"]["total"] == {
        "input": 0, "uncached_input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "jobs": 0, "cache_hit_ratio": 0.0,
    }
    for days, bucket_s in ((1, 3600), (30, 86400), (365, 86400)):
        window = daemon.http_request("GET", f"/dashboard/api/stats?days={days}&tz_offset_minutes=330").json()
        assert (window["days"], window["bucket_s"]) == (days, bucket_s)
        assert all((entry["start_s"] + 330 * 60) % bucket_s == 0 for entry in window["series"])
    for query in ("days=2", "days=x", "days=0", "days=366", "days="):
        rejected = daemon.http_request("GET", f"/dashboard/api/stats?{query}")
        assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), query
        assert rejected.json()["error"] == "days must be one of 1, 7, 30, or 365"
    for query in ("tz_offset_minutes=x", "tz_offset_minutes=1.5"):
        rejected = daemon.http_request("GET", f"/dashboard/api/stats?{query}")
        assert (rejected.status, rejected.json()["error"]) == (400, "tz_offset_minutes must be an integer"), query
    for query in ("tz_offset_minutes=1441", "tz_offset_minutes=-1441"):
        rejected = daemon.http_request("GET", f"/dashboard/api/stats?{query}")
        assert rejected.status == 400 and "between -1440 and 1440" in rejected.json()["error"], query


@pytest.mark.asyncio
async def test_daemon_stats_counts_a_closed_host_job_as_a_job_without_token_data(daemon: Any, tmp_path: Any) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, _token = await bb_open_host_job(daemon, session, root)
        await bb_call(session, "close_host_job", {"job_id": job_id, "state": "succeeded", "result": "done"})
    body = daemon.http_request("GET", "/dashboard/api/stats?days=1&tz_offset_minutes=330").json()
    assert body["work_delegated"]["by_state"] == {"succeeded": 1}
    assert body["work_delegated"]["by_agent"] == {"worker": {"succeeded": 1}}
    assert body["tokens"]["total"]["jobs"] == 0
    assert body["failover_saves"]["attempts_by_reason"] == {}
    assert body["new_sessions"]["total"] == 0
    assert sum(sum(entry["jobs_finished_by_state"].values()) for entry in body["series"]) == 1
    assert sum(len(entry["attempts_by_reason"]) for entry in body["series"]) == 0


@pytest.mark.asyncio
async def test_daemon_steps_route_stores_steps_of_a_host_job_and_rejects_bad_requests(daemon: Any, tmp_path: Any) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, token = await bb_open_host_job(daemon, session, root)
    steps = [{"title": "Edit", "status": "in_progress"}, {"title": "Test", "status": "pending"}]
    accepted = bb_worker_post(daemon, "/steps", {"token": token, "steps": steps})
    assert accepted.status == 200, accepted.body
    detail = daemon.http_request("GET", f"/dashboard/api/jobs/{job_id}").json()
    assert [(item["title"], item["status"]) for item in detail["steps"]] == [("Edit", "in_progress"), ("Test", "pending")]
    unknown = bb_worker_post(daemon, "/steps", {"token": "unknown", "steps": steps})
    assert (unknown.status, unknown.json()["code"]) == (403, "forbidden")
    for payload in ({"token": token}, {"token": token, "steps": "x"}, {"token": token, "steps": [{"title": "", "status": "done"}]},
                    {"token": token, "steps": [{"title": "x", "status": "bogus"}]}, {"steps": steps}):
        rejected = bb_worker_post(daemon, "/steps", payload)
        assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), payload
    assert token not in json.dumps(rejected.json())


@pytest.mark.asyncio
async def test_daemon_ask_route_rejects_bad_requests_and_returns_the_answer_of_the_coordinator(daemon: Any, tmp_path: Any) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, token = await bb_open_host_job(daemon, session, root)
        unknown = bb_worker_post(daemon, "/ask", {"token": "unknown", "question": "Which file?"})
        assert (unknown.status, unknown.json()["code"]) == (403, "forbidden")
        for payload in ({"token": token}, {"token": token, "question": ""}, {"token": token, "question": 5}, {"question": "x"}):
            rejected = bb_worker_post(daemon, "/ask", payload)
            assert (rejected.status, rejected.json()["code"]) == (400, "invalid_request"), payload
        results: list[Any] = []
        asking = threading.Thread(
            target=lambda: results.append(bb_worker_post(daemon, "/ask", {"token": token, "question": "Which file?"}, timeout=30)),
        )
        asking.start()
        try:
            waited: dict[str, Any] = {}
            for _ in range(100):
                waited = await bb_call(session, "wait", {"job_ids": [job_id], "timeout_s": 1})
                if waited.get("pending_question"):
                    break
            assert waited["pending_question"]["text"] == "Which file?"
            second = bb_worker_post(daemon, "/ask", {"token": token, "question": "Again?"})
            assert (second.status, second.json()["code"]) == (409, "conflict")
            await bb_call(session, "answer", {"job_id": job_id, "answer": "one.py"})
        finally:
            asking.join(30)
    assert (results[0].status, results[0].json()) == (200, {"answer": "one.py"})
