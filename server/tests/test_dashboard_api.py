"""The dashboard routes of a running daemon: state is seeded with SQL on its database, or made through MCP."""

from __future__ import annotations

import http.client
import json
import os
import sqlite3
import subprocess
import threading
import time
from collections.abc import Callable
from contextlib import closing
from datetime import UTC, datetime, timedelta
from itertools import pairwise
from pathlib import Path
from typing import Any
from urllib.parse import quote

import pytest

from tests.api.support import bb_close_host_job, bb_open_host_job
from tests.contract import conftest as contract_conftest
from tests.harness import process_group_kwargs, refract_command

# Registers the black-box daemon fixture of the contract tests for this module.
daemon = contract_conftest.daemon

DASHBOARD_HEADER = "X-Refract-Dashboard"
DASHBOARD_HEADER_VALUE = "1"
REMOVED_WORKTREES_GROUP = "Removed worktrees"


def _insert(daemon: Any, table: str, **columns: Any) -> int:
    names = ", ".join(columns)
    marks = ", ".join("?" for _ in columns)
    with closing(sqlite3.connect(daemon.db_path, timeout=10)) as connection, connection:
        cursor = connection.execute(f"INSERT INTO {table}({names}) VALUES ({marks})", tuple(columns.values()))
        return int(cursor.lastrowid or 0)


def _rows(daemon: Any, sql: str, *parameters: Any) -> list[tuple[Any, ...]]:
    with closing(sqlite3.connect(daemon.db_path, timeout=10)) as connection:
        return connection.execute(sql, parameters).fetchall()


def _project(daemon: Any, project_id: str, root: Path) -> str:
    """Record a project for a directory and return its root as the store holds it.

    A root that does not exist counts as a removed worktree once the daemon maps it, so make the directory first.
    """
    root.mkdir(parents=True, exist_ok=True)
    text = root.resolve().as_posix()
    _insert(daemon, "projects", id=project_id, root=text, created_at="2026-11-01T00:00:00+00:00")
    return text


def _job(daemon: Any, job_id: str, project_id: str, **columns: Any) -> None:
    """Record a job row. The scheduler never reads it, so a queued or running row stays as written."""
    row: dict[str, Any] = {
        "agent": "advise", "profile": "balanced", "session": "s", "prompt": "p", "plan_json": "{}", "state": "queued",
        "created_at": "2026-12-08T10:00:00+00:00",
    }
    row.update(columns)
    row.setdefault("updated_at", row["created_at"])
    _insert(daemon, "jobs", id=job_id, project_id=project_id, **row)


def _attempt(daemon: Any, job_id: str, target: str, seq: int = 1, **columns: Any) -> None:
    """Record one attempt row; target, model, duration, and tokens live on attempts."""
    row: dict[str, Any] = {"reason": "initial", "state": "succeeded", "started_at": "2026-12-08T10:00:00+00:00"}
    row.update(columns)
    _insert(daemon, "attempts", job_id=job_id, seq=seq, target=target, **row)


def _stream(daemon: Any, job_id: str, content: bytes, committed: int) -> None:
    """Write the transcript of a job and mark its first `committed` lines, as a finished append would."""
    streams = daemon.home / "streams"
    streams.mkdir(parents=True, exist_ok=True)
    (streams / f"{job_id}.jsonl").write_bytes(content)
    with closing(sqlite3.connect(daemon.db_path, timeout=10)) as connection, connection:
        connection.execute("UPDATE jobs SET events_committed=? WHERE id=?", (committed, job_id))


def _lines(events: list[dict[str, Any]]) -> bytes:
    return "".join(json.dumps(event, separators=(",", ":")) + "\n" for event in events).encode()


def _get(daemon: Any, path: str, status: int = 200) -> dict[str, Any]:
    response = daemon.http_request("GET", path)
    assert response.status == status, (path, response.body)
    assert response.headers["cache-control"] == "no-store", path
    return response.json()


def _ids(body: dict[str, Any], key: str = "jobs") -> list[str]:
    return [item["id"] for item in body[key]]


def _post(daemon: Any, path: str, body: Any, status: int = 200) -> dict[str, Any]:
    response = daemon.http_request("POST", path, body=body, headers=bb_browser_headers(daemon))
    assert response.status == status, (path, body, response.body)
    assert response.headers["cache-control"] == "no-store", path
    assert "access-control-allow-origin" not in response.headers, path
    return response.json()


def _until(probe: Callable[[], Any], timeout_s: float = 20.0) -> Any:
    deadline = time.monotonic() + timeout_s
    while not (value := probe()):
        assert time.monotonic() < deadline, "the condition did not become true"
        time.sleep(0.05)
    return value


def _git(cwd: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", *args],
        cwd=cwd, check=True, capture_output=True,
    )


def _repository(root: Path, branch: str) -> Path:
    root.mkdir(parents=True)
    _git(root, "init", "-b", branch)
    _git(root, "commit", "--allow-empty", "-m", "base")
    return root


def assert_no_forbidden_keys(obj: Any) -> None:
    forbidden = {"token", "future", "deadline", "execution_plan", "plan_json", "pgid"}
    if isinstance(obj, dict):
        for key, value in obj.items():
            assert key not in forbidden, f"Forbidden key '{key}' found in the response"
            assert_no_forbidden_keys(value)
    elif isinstance(obj, list):
        for item in obj:
            assert_no_forbidden_keys(item)


# ---- CSRF ---------------------------------------------------------------------------------------------------------


def test_post_actions_reject_broken_csrf_rules_with_status_and_message(daemon: Any) -> None:
    port = daemon.port
    path = "/dashboard/api/jobs/job-1/cancel"
    good = bb_browser_headers(daemon)
    cases: list[tuple[dict[str, str | None], int, str, str]] = [
        ({"Origin": None}, 403, "csrf_rejected", "CSRF check failed: Origin header required"),
        ({"Origin": ""}, 403, "csrf_rejected", "CSRF check failed: Origin header required"),
        ({"Origin": "null"}, 403, "csrf_rejected", "CSRF check failed: Origin header required"),
        ({"Origin": "NULL"}, 403, "csrf_rejected", "CSRF check failed: Origin header required"),
        ({"Origin": "not-a-url"}, 403, "csrf_rejected", "CSRF check failed: non-loopback Origin"),
        ({"Origin": f"http://evil.example:{port}"}, 403, "csrf_rejected", "CSRF check failed: non-loopback Origin"),
        ({"Origin": f"https://127.0.0.1:{port}"}, 403, "csrf_rejected", "CSRF check failed: scheme mismatch"),
        ({"Origin": f"http://localhost:{port}"}, 403, "csrf_rejected", "CSRF check failed: host mismatch"),
        ({"Origin": "http://127.0.0.1:abc"}, 403, "csrf_rejected", "CSRF check failed: invalid Origin port"),
        ({"Origin": "http://127.0.0.1:99999"}, 403, "csrf_rejected", "CSRF check failed: invalid Origin port"),
        ({"Origin": "http://localhost:abc"}, 403, "csrf_rejected", ""),
        ({"Origin": "http://localhost:99999"}, 403, "csrf_rejected", ""),
        ({"Origin": "http://127.0.0.1:9"}, 403, "csrf_rejected", "CSRF check failed: port mismatch"),
        ({"Origin": "http://127.0.0.1"}, 403, "csrf_rejected", "CSRF check failed: port mismatch"),
        # Pins current behavior, not intended behavior: a loopback IPv6 origin is rejected today.
        (
            {"Origin": f"http://[::1]:{port}", "Host": f"[::1]:{port}"},
            403, "csrf_rejected", "CSRF check failed: non-loopback Origin",
        ),
        ({"Sec-Fetch-Site": "cross-site"}, 403, "csrf_rejected", "CSRF check failed: Sec-Fetch-Site must be same-origin"),
        ({DASHBOARD_HEADER: None}, 403, "csrf_rejected", "CSRF check failed: missing or invalid dashboard header"),
        ({DASHBOARD_HEADER: "0"}, 403, "csrf_rejected", "CSRF check failed: missing or invalid dashboard header"),
        ({"Content-Type": None}, 415, "unsupported_media_type", "Content-Type must be application/json"),
        ({"Content-Type": "text/plain"}, 415, "unsupported_media_type", "Content-Type must be application/json"),
    ]
    for change, status, code, message in cases:
        headers = {name: value for name, value in {**good, **change}.items() if value is not None}
        response = daemon.http_request("POST", path, body=b"{}", headers=headers)
        body = response.json()
        assert (response.status, body["code"]) == (status, code), (change, body)
        if message:
            assert body["error"] == message, change
        assert response.headers["cache-control"] == "no-store"
        assert "access-control-allow-origin" not in response.headers
    malformed = daemon.http_request("POST", path, body=b"{bad-json", headers=good)
    assert (malformed.status, malformed.json()["code"]) == (400, "invalid_request")


def test_post_actions_accept_same_origin_requests(daemon: Any) -> None:
    good = bb_browser_headers(daemon)
    for change in (
        {},
        {"Sec-Fetch-Site": "same-origin"},
        {"Sec-Fetch-Site": " Same-Origin "},
        {"Content-Type": "Application/JSON; charset=utf-8"},
        {"Origin": f"HTTP://127.0.0.1:{daemon.port}"},
        {"Origin": "http://127.0.0.1", "Host": "127.0.0.1"},
    ):
        response = daemon.http_request(
            "POST", "/dashboard/api/jobs/job-1/cancel", body=b"{}", headers={**good, **change},
        )
        # The request passed the CSRF check and reached the runtime, which has no such job.
        assert (response.status, response.json()["code"]) == (404, "unknown_job"), change


# ---- job actions --------------------------------------------------------------------------------------------------


def test_post_dismiss_and_undismiss_follow_the_job_state_and_preserve_updated_at(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "dismiss")
    stamp = "2026-01-01T00:00:00+00:00"
    states = ("failed", "cancelled", "interrupted", "queued", "running", "succeeded")
    for state in states:
        _job(daemon, f"job-{state}", "p1", state=state, updated_at=stamp)

    def stored(job_id: str) -> tuple[Any, ...]:
        return _rows(daemon, "SELECT dismissed, updated_at FROM jobs WHERE id=?", job_id)[0]

    for state in states[:3]:
        job_id = f"job-{state}"
        for dismissed in (True, False):
            body = _post(daemon, f"/dashboard/api/jobs/{job_id}/dismiss", {"dismissed": dismissed})
            assert body == {"job_id": job_id, "dismissed": dismissed}
            assert stored(job_id) == (int(dismissed), stamp)
    for state in states[3:]:
        job_id = f"job-{state}"
        body = _post(daemon, f"/dashboard/api/jobs/{job_id}/dismiss", {"dismissed": True}, 409)
        assert body["code"] == "invalid_state"
        assert stored(job_id) == (0, stamp)


@pytest.mark.asyncio
async def test_pending_question_shows_on_the_read_routes_and_takes_a_dashboard_answer(
    daemon: Any, tmp_path: Path,
) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, token = await bb_open_host_job(daemon, session, root)
    _project(daemon, "quiet", tmp_path / "quiet")
    _job(daemon, "job-quiet", "quiet", state="running", started_at="2026-12-08T10:00:00+00:00")
    answer_path = f"/dashboard/api/jobs/{job_id}/answer"
    results: list[Any] = []
    asking = threading.Thread(
        target=lambda: results.append(
            bb_worker_post(daemon, "/ask", {"token": token, "question": " Continue? "}, timeout=30)
        ),
    )
    asking.start()
    try:
        pending = _until(lambda: _get(daemon, f"/dashboard/api/jobs/{job_id}")["pending_question"])
        question_id = pending["question_id"]
        # The registry trims the question.
        assert pending == {"question_id": question_id, "text": "Continue?"}
        assert_no_forbidden_keys(_get(daemon, f"/dashboard/api/jobs/{job_id}"))
        assert _get(daemon, "/dashboard/api/jobs/job-quiet")["pending_question"] is None

        live = {row["id"]: row for row in _get(daemon, "/dashboard/api/live")["jobs"]}
        assert (live[job_id]["state"], live[job_id]["pending_question"]) == ("running", True)
        assert (live["job-quiet"]["state"], live["job-quiet"]["pending_question"]) == ("running", False)

        active = {row["id"]: row for row in _get(daemon, "/dashboard/api/overview")["active"]}
        assert (active[job_id]["pending_question"]["question_id"], active[job_id]["pending_question"]["text"]) == (
            question_id, "Continue?",
        )
        assert active["job-quiet"]["pending_question"] is None

        stale = _post(daemon, answer_path, {"answer": "Proceed", "question_id": "stale-qid"}, 409)
        assert stale["code"] == "invalid_state"
        for bad in ({"answer": "Proceed", "question_id": None}, {"answer": "", "question_id": question_id}):
            assert _post(daemon, answer_path, bad, 400)["code"] == "invalid_request"
        answered = _post(daemon, answer_path, {"answer": "Proceed with step 2", "question_id": question_id})
        assert answered == {"job_id": job_id, "state": "running", "success": True}
    finally:
        asking.join(30)
    assert results[0].json() == {"answer": "Proceed with step 2"}
    # The dashboard answers as the user, not as the Coordinator.
    authors = _rows(daemon, "SELECT author_kind FROM posts WHERE body LIKE '%Proceed with step 2%'")
    assert authors == [("user",)]


# ---- job list -----------------------------------------------------------------------------------------------------


def test_get_jobs_contract_and_summary_keys(daemon: Any, tmp_path: Path) -> None:
    root = _project(daemon, "proj-1", tmp_path / "project")
    _job(
        daemon, "job-alpha", "proj-1", agent="agent-alpha", prompt="run alpha", session="sess-1", from_job="job-orig",
        state="succeeded", failure_kind="transient",
    )
    _attempt(daemon, "job-alpha", "target-1")

    body = _get(daemon, "/dashboard/api/jobs")

    assert set(body) == {"jobs", "next_cursor", "options"}
    assert body["next_cursor"] is None
    assert body["options"] == {
        "states": ["succeeded"],
        "projects": [{"id": "proj-1", "root": root}],
        "repos": [
            {"root": root, "worktrees": [{"project_id": "proj-1", "root": root, "branch": "", "removed": False}]}
        ],
        "agents": ["agent-alpha"],
        "targets": ["target-1"],
    }
    [job] = body["jobs"]
    assert set(job) == {
        "id", "state", "project_id", "project_root", "repo_root", "branch", "removed",
        "agent", "profile", "target", "effective_reasoning", "session", "from_job", "failure_kind", "dismissed",
        "created_at", "updated_at", "title", "host",
    }
    assert job["host"] is False
    assert job["dismissed"] is False
    assert (job["effective_reasoning"], job["repo_root"], job["branch"], job["removed"]) == ("", None, None, None)
    assert (job["id"], job["state"], job["project_id"], job["project_root"]) == (
        "job-alpha", "succeeded", "proj-1", root,
    )
    assert (job["agent"], job["profile"], job["target"], job["session"]) == (
        "agent-alpha", "balanced", "target-1", "sess-1",
    )
    assert (job["from_job"], job["failure_kind"]) == ("job-orig", "transient")


def test_get_jobs_filters_and_pagination(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "r1")
    _project(daemon, "p2", tmp_path / "r2")
    for index in range(4):
        job_id = f"job_num_{index}"
        _job(
            daemon, job_id, "p1" if index < 2 else "p2", agent="wf-1" if index % 2 == 0 else "wf-2",
            state="running" if index == 0 else "succeeded", created_at=f"2026-11-05T12:00:0{index}+00:00",
        )
        _attempt(daemon, job_id, f"tg-{index % 2}")

    running = _get(daemon, "/dashboard/api/jobs?state=running")
    assert _ids(running) == ["job_num_0"]
    # The options stay unfiltered.
    assert running["options"]["states"] == ["running", "succeeded"]
    assert set(_ids(_get(daemon, "/dashboard/api/jobs?project=p2"))) == {"job_num_2", "job_num_3"}
    assert len(_get(daemon, "/dashboard/api/jobs?q=_num_")["jobs"]) == 4

    first = _get(daemon, "/dashboard/api/jobs?limit=2")
    assert _ids(first) == ["job_num_3", "job_num_2"]
    assert first["next_cursor"] is not None
    second = _get(daemon, f"/dashboard/api/jobs?limit=2&cursor={quote(first['next_cursor'], safe='')}")
    assert _ids(second) == ["job_num_1", "job_num_0"]
    assert second["next_cursor"] is None

    for query in ("limit=0", "limit=201", "limit=abc", "cursor=invalid-cursor"):
        assert _get(daemon, f"/dashboard/api/jobs?{query}", 400)["code"] == "invalid_request", query


def test_get_jobs_reads_no_result_files(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "proj", tmp_path / "proj")
    _job(daemon, "job-1", "proj", state="succeeded")
    # A directory in the place of the result file makes every read of it fail.
    (daemon.home / "results" / "job-1.md").mkdir(parents=True)

    body = _get(daemon, "/dashboard/api/jobs")

    assert _ids(body) == ["job-1"]
    assert "result" not in body["jobs"][0]


def test_get_jobs_q_matches_all_seven_fields_case_insensitive_escaped_and_max_length(
    daemon: Any, tmp_path: Path,
) -> None:
    _project(daemon, "p1", tmp_path / "alpha_root" / "service")
    _project(daemon, "p2", tmp_path / "beta" / "other")
    _job(daemon, "job-id-uniq", "p1", agent="agent-one", profile="prof-fast", session="sess-one", state="failed")
    _job(daemon, "job-other", "p2", agent="agent-two", profile="prof-slow", session="sess-two", state="succeeded")
    _attempt(daemon, "job-id-uniq", "tgt-primary")
    _attempt(daemon, "job-other", "tgt-backup")

    for term in ("ID-UNIQ", "ALPHA_ROOT", "FAILED", "AGENT-ONE", "PROF-FAST", "TGT-PRIMARY", "SESS-ONE"):
        assert _ids(_get(daemon, f"/dashboard/api/jobs?q={term}")) == ["job-id-uniq"], term
    # An underscore is escaped and is no wildcard.
    assert _get(daemon, "/dashboard/api/jobs?q=alphaXroot")["jobs"] == []
    # Another filter applies to the whole OR group of the search.
    assert _get(daemon, "/dashboard/api/jobs?state=succeeded&q=AGENT-ONE")["jobs"] == []
    assert _get(daemon, f"/dashboard/api/jobs?q={'a' * 200}")["jobs"] == []
    assert _get(daemon, f"/dashboard/api/jobs?q={'a' * 201}", 400)["code"] == "invalid_request"


def _mapped_jobs(daemon: Any) -> dict[str, Any] | None:
    """The job list with removed worktrees, once the repository refresher has mapped every project root."""
    path = "/dashboard/api/jobs?show_removed=1"
    if any(job["repo_root"] is None for job in _get(daemon, path)["jobs"]):
        return None
    # The route reads the map for the options before the jobs, so a refresh between the two reads leaves the options
    # of the first mapped response stale. The next response reads the new map for both.
    return _get(daemon, path)


def test_get_jobs_repo_metadata_options_filter_and_pagination(daemon: Any, tmp_path: Path) -> None:
    repo_a = _repository(tmp_path / "repo-a", "main")
    wt_a = repo_a / ".claude" / "worktrees" / "wt-ui"
    _git(repo_a, "worktree", "add", "-b", "feat/ui", str(wt_a))
    repo_b = _repository(tmp_path / "repo-b", "dev")
    norm_a = _project(daemon, "p-a-main", repo_a)
    norm_wt_a = _project(daemon, "p-a-wt", wt_a)
    norm_b = _project(daemon, "p-b", repo_b)
    # These two directories are gone: one inside repository A, one outside every repository.
    norm_gone_a = (repo_a.resolve() / ".claude" / "worktrees" / "wt-gone").as_posix()
    norm_orphan = (tmp_path.resolve() / "orphan-gone").as_posix()
    for project_id, root in (("p-a-gone", norm_gone_a), ("p-orphan", norm_orphan)):
        _insert(daemon, "projects", id=project_id, root=root, created_at="2026-11-01T00:00:00+00:00")
    for second, (job_id, project_id) in enumerate(
        (
            ("job-a1", "p-a-main"), ("job-b1", "p-b"), ("job-a2", "p-a-wt"), ("job-o1", "p-orphan"),
            ("job-a3", "p-a-gone"), ("job-b2", "p-b"),
        ),
        start=1,
    ):
        _job(daemon, job_id, project_id, created_at=f"2026-12-08T10:00:0{second}+00:00")

    body = _until(lambda: _mapped_jobs(daemon))
    by_id = {job["id"]: (job["repo_root"], job["branch"], job["removed"]) for job in body["jobs"]}
    assert by_id["job-a1"] == (norm_a, "main", False)
    assert by_id["job-a2"] == (norm_a, "feat/ui", False)
    detail = _get(daemon, "/dashboard/api/jobs/job-a2")
    assert (detail["repo_root"], detail["branch"], detail["removed"]) == by_id["job-a2"]
    assert by_id["job-a3"] == (norm_a, "", True)
    assert by_id["job-b1"] == (norm_b, "dev", False)
    assert by_id["job-o1"] == (REMOVED_WORKTREES_GROUP, "", True)

    main = {"project_id": "p-a-main", "root": norm_a, "branch": "main", "removed": False}
    linked = {"project_id": "p-a-wt", "root": norm_wt_a, "branch": "feat/ui", "removed": False}
    gone = {"project_id": "p-a-gone", "root": norm_gone_a, "branch": "", "removed": True}
    other = {"root": norm_b, "worktrees": [{"project_id": "p-b", "root": norm_b, "branch": "dev", "removed": False}]}
    orphan = {
        "root": REMOVED_WORKTREES_GROUP,
        "worktrees": [{"project_id": "p-orphan", "root": norm_orphan, "branch": "", "removed": True}],
    }
    # By default, the jobs of removed worktrees and their options are hidden.
    default_body = _get(daemon, "/dashboard/api/jobs")
    assert set(_ids(default_body)) == {"job-a1", "job-a2", "job-b1", "job-b2"}
    assert default_body["options"]["repos"] == [{"root": norm_a, "worktrees": [main, linked]}, other]
    assert all(set(item) == {"id", "root"} for item in body["options"]["projects"])
    # Worktrees: main first, then active, then removed. The group of removed worktrees comes last.
    assert body["options"]["repos"] == [{"root": norm_a, "worktrees": [main, linked, gone]}, other, orphan]

    repo_query = quote(norm_a, safe="")
    first = _get(daemon, f"/dashboard/api/jobs?repo={repo_query}&limit=2&show_removed=1")
    assert _ids(first) == ["job-a3", "job-a2"]
    cursor = quote(first["next_cursor"], safe="")
    second_page = _get(daemon, f"/dashboard/api/jobs?repo={repo_query}&limit=2&cursor={cursor}&show_removed=1")
    assert _ids(second_page) == ["job-a1"]
    assert second_page["next_cursor"] is None

    removed_query = quote(REMOVED_WORKTREES_GROUP, safe="")
    assert _get(daemon, f"/dashboard/api/jobs?repo={removed_query}")["jobs"] == []
    assert _ids(_get(daemon, f"/dashboard/api/jobs?repo={removed_query}&show_removed=1")) == ["job-o1"]

    unknown = _get(daemon, "/dashboard/api/jobs?repo=%2Fno%2Fsuch%2Frepo")
    assert (unknown["jobs"], unknown["next_cursor"], len(unknown["options"]["repos"])) == ([], None, 2)
    for query in ("repo=%2Fno%2Fsuch%2Frepo&cursor=not-valid", f"repo={repo_query}&project=p-a-main"):
        assert _get(daemon, f"/dashboard/api/jobs?{query}", 400)["code"] == "invalid_request", query


@pytest.mark.asyncio
async def test_get_jobs_show_dismissed_and_show_removed_pagination_and_isolation(
    daemon: Any, tmp_path: Path,
) -> None:
    active = _repository(tmp_path / "active", "main")
    active_root = _project(daemon, "p-active", active)
    _project(daemon, "p-unmapped", tmp_path / "unmapped")
    _insert(
        daemon, "projects", id="p-removed", root=(tmp_path.resolve() / "gone").as_posix(),
        created_at="2026-11-01T00:00:00+00:00",
    )
    # Newer hidden jobs come before older visible jobs, so the filter must run before the page limit.
    for second, (job_id, project_id, state, dismissed) in enumerate(
        (
            ("j1-vis", "p-active", "succeeded", 0),
            ("j2-unmapped", "p-unmapped", "failed", 0),
            ("j3-vis", "p-active", "failed", 0),
            ("j4-dismissed", "p-active", "failed", 1),
            ("j5-removed", "p-removed", "failed", 0),
            ("j6-dismissed", "p-active", "cancelled", 1),
        ),
        start=1,
    ):
        stamp = (datetime.now(UTC) - timedelta(minutes=10) + timedelta(seconds=second)).isoformat()
        _job(
            daemon, job_id, project_id, state=state, dismissed=dismissed, created_at=stamp, finished_at=stamp,
        )
    _until(lambda: _mapped_jobs(daemon))

    first = _get(daemon, "/dashboard/api/jobs?limit=2")
    assert _ids(first) == ["j3-vis", "j2-unmapped"]
    assert [job["dismissed"] for job in first["jobs"]] == [False, False]
    second_page = _get(daemon, f"/dashboard/api/jobs?limit=2&cursor={quote(first['next_cursor'], safe='')}")
    assert _ids(second_page) == ["j1-vis"]
    assert second_page["next_cursor"] is None
    # Only "1" turns a filter off.
    for query in ("show_dismissed=0", "show_dismissed=true", "show_removed=0", "show_removed=yes"):
        assert _ids(_get(daemon, f"/dashboard/api/jobs?{query}")) == ["j3-vis", "j2-unmapped", "j1-vis"], query

    with_dismissed = _get(daemon, "/dashboard/api/jobs?show_dismissed=1")
    assert _ids(with_dismissed) == ["j6-dismissed", "j4-dismissed", "j3-vis", "j2-unmapped", "j1-vis"]
    assert [job["dismissed"] for job in with_dismissed["jobs"]] == [True, True, False, False, False]
    assert _ids(_get(daemon, "/dashboard/api/jobs?show_removed=1")) == ["j5-removed", "j3-vis", "j2-unmapped", "j1-vis"]
    assert len(_get(daemon, "/dashboard/api/jobs?show_dismissed=1&show_removed=1")["jobs"]) == 6

    # The detail route still returns dismissed jobs and jobs of removed worktrees.
    assert _get(daemon, "/dashboard/api/jobs/j6-dismissed")["dismissed"] is True
    assert _get(daemon, "/dashboard/api/jobs/j5-removed")["dismissed"] is False

    failures = _get(daemon, "/dashboard/api/overview")["recent_failures"]
    assert failures["count"] == 3
    assert "j4-dismissed" not in _ids(failures)

    _job(daemon, "j7-active", "p-active", created_at=datetime.now(UTC).isoformat())
    async with daemon.mcp_session() as session:
        waited = await bb_call(session, "wait", {"job_ids": ["j4-dismissed"], "timeout_s": 1})
        listed = await bb_call(session, "list", {"path": active_root})
    assert "dismissed" not in waited and "dismissed" not in waited["job"]
    assert [entry["id"] for entry in listed["active"]] == ["j7-active"]
    assert {entry["id"] for entry in listed["recent"]} == {"j6-dismissed", "j4-dismissed", "j3-vis", "j1-vis"}
    assert all("dismissed" not in entry for entry in [*listed["active"], *listed["recent"]])


def test_get_memory_lists_what_the_memory_command_wrote(daemon: Any, tmp_path: Path) -> None:
    project = tmp_path / "project"
    project.mkdir()

    def add(tier: str, title: str, *extra: str) -> str:
        done = subprocess.run(
            [*refract_command(), "memory", "add", "--tier", tier, "--kind", "style", "--confidence", "stated",
             "--title", title, *extra, "--path", str(project)],
            input=b"Because.\n", capture_output=True, timeout=60, check=True, **process_group_kwargs(),
            env={**{key: value for key, value in os.environ.items() if key != "REFRACT_JOB_ID"}, "REFRACT_HOME": str(daemon.home)},
        )
        return done.stdout.decode("utf-8").split()[1].rstrip(":")

    old = add("global", "Old rule", "--pin")
    new = add("global", "New rule", "--supersedes", old)
    local = add("project", "Local rule")

    everyone, repository = _get(daemon, "/dashboard/api/memory")["scopes"]
    assert (everyone["tier"], everyone["root"], _entry_ids(everyone, "active")) == ("global", "", [new])
    assert everyone["active"][0]["pinned"] is True
    assert (everyone["active"][0]["title"], everyone["active"][0]["reason"]) == ("New rule", "Because.")
    assert _entry_ids(everyone, "superseded") == [old]
    assert (repository["tier"], repository["root"]) == ("project", project.resolve().as_posix())
    assert _entry_ids(repository, "active") == [local]
    assert (everyone["unreadable"], everyone["error"]) == ([], None)


def _entry_ids(scope: dict[str, Any], group: str) -> list[str]:
    return [entry["id"] for entry in scope[group]]


# ---- job detail and output ----------------------------------------------------------------------------------------


def test_get_job_detail_contract_and_forbidden_keys(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "proj-1", tmp_path / "project")
    _job(
        daemon, "job-detail-test", "proj-1", prompt="the prompt string", plan_json='{"forbidden": "plan"}',
        session="sess-1", from_job="job-source", state="succeeded", error="an error message", pgid=1234,
        started_at="2026-11-05T12:01:00+00:00", finished_at="2026-11-05T12:02:00+00:00",
    )
    _attempt(
        daemon, "job-detail-test", "target-main", model="claude-3", duration_ms=450, tok_context_used=100,
        tok_context_window=200, tok_input=50, tok_output=25, tok_cache_read=10, tok_cache_write=5,
    )
    results = daemon.home / "results"
    results.mkdir(parents=True, exist_ok=True)
    (results / "job-detail-test.md").write_text("the result text", encoding="utf-8")

    body = _get(daemon, "/dashboard/api/jobs/job-detail-test")

    assert set(body) == {
        "id", "state", "project_id", "project_root", "repo_root", "branch", "removed", "agent", "profile",
        "target", "session", "from_job", "failure_kind", "dismissed", "created_at", "updated_at",
        "started_at", "finished_at", "prompt", "result", "pending_question", "steps", "timeout_s", "target_count",
        "reasoning", "effective_reasoning",
        "attempts", "title", "host", "backend_session_id",
    }
    assert body["dismissed"] is False
    assert (body["id"], body["state"], body["project_id"]) == ("job-detail-test", "succeeded", "proj-1")
    assert (body["agent"], body["profile"], body["target"]) == ("advise", "balanced", "target-main")
    assert (body["session"], body["from_job"], body["failure_kind"]) == ("sess-1", "job-source", None)
    assert body["started_at"] == "2026-11-05T12:01:00+00:00"
    assert body["finished_at"] == "2026-11-05T12:02:00+00:00"
    assert body["prompt"] == "the prompt string"
    assert (body["timeout_s"], body["target_count"], body["reasoning"]) == (None, None, "")
    assert body["effective_reasoning"] == ""
    assert body["result"] == {
        "text": "the result text", "error": "an error message", "failure_kind": None, "model": "claude-3",
        "duration_ms": 450,
        "tokens": {
            "context_used": 100, "context_window": 200, "input": 50, "output": 25, "cache_read": 10, "cache_write": 5,
        },
    }
    assert (body["pending_question"], body["steps"]) == (None, None)
    assert_no_forbidden_keys(body)
    assert _get(daemon, "/dashboard/api/jobs/nonexistent-job", 404)["code"] == "unknown_job"


def test_job_detail_reads_timeout_target_count_and_reasoning_from_the_stored_plan(
    daemon: Any, tmp_path: Path,
) -> None:
    _project(daemon, "p", tmp_path / "p")
    plans = {
        "j-plan": json.dumps({"selection": {"targets": ["a", "b", "c"], "timeout_s": 900, "reasoning": "high"}}),
        "j-zero": json.dumps({"selection": {"targets": ["a"], "timeout_s": 0}}),
        "j-bad": json.dumps({"selection": {"targets": "a", "timeout_s": "x", "reasoning": 123}}),
        "j-junk": "not json",
    }
    for job_id, plan in plans.items():
        _job(daemon, job_id, "p", plan_json=plan)

    details = {job_id: _get(daemon, f"/dashboard/api/jobs/{job_id}") for job_id in plans}

    assert {job_id: (body["timeout_s"], body["target_count"], body["reasoning"]) for job_id, body in details.items()} == {
        "j-plan": (900, 3, "high"), "j-zero": (0, 1, ""), "j-bad": (None, None, ""), "j-junk": (None, None, ""),
    }


@pytest.mark.asyncio
async def test_job_detail_attempts_match_mcp_wait_which_leaves_out_dashboard_only_fields(
    daemon: Any, tmp_path: Path,
) -> None:
    _project(daemon, "p1", tmp_path / "repo-attempts")
    _job(
        daemon, "job-multi-attempt", "p1", agent="worker", state="succeeded",
        plan_json=json.dumps({"selection": {"targets": ["t1", "t2"], "timeout_s": 600}}),
    )
    _job(daemon, "job-no-attempt", "p1", state="cancelled")
    # Seq 2 goes in before seq 1, to check the order by seq.
    _attempt(
        daemon, "job-multi-attempt", "t2", seq=2, reason="fallback", backend="codex", model="gpt-5", replay_safe=0,
        started_at="2026-12-08T08:05:00+00:00", finished_at="2026-12-08T08:06:00+00:00", duration_ms=60000,
        tok_context_used=1200, tok_context_window=200000, tok_input=800, tok_output=400, tok_cache_read=250,
        tok_cache_write=50,
    )
    _attempt(
        daemon, "job-multi-attempt", "t1", backend="claude", state="failed", failure_kind="transient", replay_safe=1,
        started_at="2026-12-08T08:00:00+00:00", finished_at="2026-12-08T08:01:00+00:00", duration_ms=1500,
    )

    detail = _get(daemon, "/dashboard/api/jobs/job-multi-attempt")
    empty = _get(daemon, "/dashboard/api/jobs/job-no-attempt")
    async with daemon.mcp_session() as session:
        waited = await bb_call(session, "wait", {"job_ids": ["job-multi-attempt"], "timeout_s": 1})
        waited_empty = await bb_call(session, "wait", {"job_ids": ["job-no-attempt"], "timeout_s": 1})

    assert set(waited) == {
        "job", "result", "truncated", "result_path", "pending_question", "failure_kind", "next_target", "model",
        "duration_ms", "tokens", "attempts", "steps", "error",
    }
    assert "timeout_s" not in json.dumps(waited) and "target_count" not in json.dumps(waited)
    # The dashboard adds the worker session of each attempt; MCP `wait` leaves it out.
    assert [item.pop("backend_session_id") for item in detail["attempts"]] == [None, None]
    assert all("backend_session_id" not in item for item in waited["attempts"])
    assert detail["attempts"] == waited["attempts"]
    assert [item["seq"] for item in detail["attempts"]] == [1, 2]
    assert [item["replay_safe"] for item in detail["attempts"]] == [True, False]
    assert all(type(item["replay_safe"]) is bool for item in detail["attempts"])
    keys = ["context_used", "context_window", "input", "output", "cache_read", "cache_write"]
    assert [list(item["tokens"]) for item in detail["attempts"]] == [keys, keys]
    assert detail["attempts"][0]["tokens"] == dict.fromkeys(keys)
    assert detail["attempts"][1]["tokens"] == dict(zip(keys, (1200, 200000, 800, 400, 250, 50), strict=True))
    assert_no_forbidden_keys(detail)
    assert empty["attempts"] == waited_empty["attempts"] == []


def test_effective_reasoning_across_jobs_overview_and_detail(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "one")
    override = json.dumps({"selection": {"targets": ["t1", "t2"], "reasoning": "low"}})
    # A queued job with an override and no attempt.
    _job(daemon, "j-queued", "p1", plan_json=override)
    # A running job whose latest attempt differs from the override.
    _job(daemon, "j-running", "p1", state="running", plan_json=override, started_at="2026-12-08T09:00:00+00:00")
    # A finished job with no override, which used the default of its target.
    _job(
        daemon, "j-done", "p1", state="succeeded", plan_json=json.dumps({"selection": {"targets": ["t1"]}}),
        finished_at="2026-12-08T09:05:00+00:00",
    )
    # The attempts go in out of seq order, so the latest seq decides.
    _attempt(daemon, "j-running", "t2", seq=2, reason="fallback", reasoning="high", state="running")
    _attempt(daemon, "j-running", "t1", reasoning="xhigh", state="failed")
    _attempt(daemon, "j-done", "t1", reasoning="medium")

    listed = {job["id"]: job["effective_reasoning"] for job in _get(daemon, "/dashboard/api/jobs")["jobs"]}
    assert listed == {"j-queued": "", "j-running": "high", "j-done": "medium"}
    active = {job["id"]: job["effective_reasoning"] for job in _get(daemon, "/dashboard/api/overview")["active"]}
    assert active == {"j-queued": "", "j-running": "high"}
    for job_id, expected_override, effective in (
        ("j-queued", "low", ""), ("j-running", "low", "high"), ("j-done", "", "medium"),
    ):
        detail = _get(daemon, f"/dashboard/api/jobs/{job_id}")
        assert (detail["reasoning"], detail["effective_reasoning"]) == (expected_override, effective), job_id


def test_get_output_1200_events_pagination(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    _job(daemon, "job-stream", "p1", state="running")
    events = [{"kind": f"evt-{number}", "data": {"num": number}} for number in range(1, 1201)]
    _stream(daemon, "job-stream", _lines(events), len(events))

    for query, first, last, has_more in (("", 1, 500, True), ("?after=500", 501, 1000, True), ("?after=1000", 1001, 1200, False)):
        body = _get(daemon, f"/dashboard/api/jobs/job-stream/output{query}")
        assert (body["available"], body["state"], body["terminal"]) == (True, "running", False)
        assert [event["seq"] for event in body["events"]] == list(range(first, last + 1))
        assert (body["next"], body["has_more"]) == (last, has_more)


def test_get_output_partial_final_line_withheld(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    _job(daemon, "job-partial", "p1", state="running")
    content = _lines([{"kind": "evt-1"}, {"kind": "evt-2"}]) + b'{"kind": "evt-incomplete"'
    _stream(daemon, "job-partial", content, 2)

    body = _get(daemon, "/dashboard/api/jobs/job-partial/output")

    assert [event["seq"] for event in body["events"]] == [1, 2]
    assert (body["next"], body["has_more"], body["available"]) == (2, False, True)


def test_get_output_authoritative_seq_and_invalid_utf8(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    _job(daemon, "job-seq-test", "p1", state="running")
    content = _lines([{"kind": "evt-1", "seq": 999}, {"kind": "evt-2", "seq": "not-an-int"}])
    _stream(daemon, "job-seq-test", content + b'{"kind": "evt-\xff-corrupt", "data": {}}\n', 3)

    body = _get(daemon, "/dashboard/api/jobs/job-seq-test/output")

    assert [event["seq"] for event in body["events"]] == [1, 2, 3]
    assert [event["kind"] for event in body["events"][:2]] == ["evt-1", "evt-2"]
    assert body["next"] == 3


def test_get_output_missing_stream_file(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    _job(daemon, "job-done", "p1", state="succeeded")

    assert _get(daemon, "/dashboard/api/jobs/job-done/output") == {
        "events": [], "next": 0, "has_more": False, "available": False, "state": "succeeded", "terminal": True,
    }


def test_get_targets_contract(daemon: Any) -> None:
    body = _get(daemon, "/dashboard/api/targets")

    models = {target["id"]: target["model"] for target in body["targets"]}
    assert models == {
        "claude-primary": "fake-claude", "claude-secondary": "fake-claude-2", "agy-nonstream": "fake-agy",
        "codex-primary": "fake-codex", "codex-retry": "fake-codex",
    }
    assert body["config"]["valid"] is True
    assert Path(body["config"]["source_path"]).resolve() == daemon.config_path.resolve()


def test_get_quotas_serves_disabled_quotas_with_and_without_refresh(daemon: Any) -> None:
    # The daemon runs with REFRACT_QUOTA_PROBE=0.
    for path in ("/dashboard/api/quotas", "/dashboard/api/quotas?refresh=1"):
        body = _get(daemon, path)
        assert set(body) == {"probing", "providers", "poll_interval_s"}
        assert body["probing"] is False
        assert [entry["id"] for entry in body["providers"]] == ["claude", "codex", "antigravity"]
        assert all(entry["status"] == "disabled" for entry in body["providers"])
        assert all(entry["hint"] == "Quota probes are off" for entry in body["providers"])


# ---- ask route ----------------------------------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_ask_route_rejects_a_malformed_body_and_prefers_the_body_then_header_then_query_job_id(
    daemon: Any, tmp_path: Path,
) -> None:
    for payload in (b"", b"not-json", b"[1]"):
        rejected = bb_worker_post(daemon, "/ask", payload)
        assert (rejected.status, rejected.json()["code"], rejected.json()["error"]) == (
            400, "invalid_request", "Malformed request body",
        ), payload
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, token = await bb_open_host_job(daemon, session, root)
    results: list[Any] = []
    asking = threading.Thread(
        target=lambda: results.append(bb_worker_post(daemon, "/ask", {"token": token, "question": "q"}, timeout=30)),
    )
    asking.start()
    try:
        _until(lambda: _get(daemon, f"/dashboard/api/jobs/{job_id}")["pending_question"])
        # With a question open, a request that passes the job ID check is a conflict and a mismatch is forbidden.
        for body_id, header_id, query_id, status in (
            (job_id, "other", "other", 409),
            ("other", job_id, job_id, 403),
            (None, job_id, "other", 409),
            (None, "other", job_id, 403),
            (None, None, job_id, 409),
            (None, None, "other", 403),
            (None, None, None, 409),
        ):
            payload = {"token": token, "question": "again"} | ({"job_id": body_id} if body_id else {})
            response = bb_worker_post(
                daemon,
                "/ask" + (f"?job_id={query_id}" if query_id else ""),
                payload,
                headers={"X-Refract-Job-Id": header_id} if header_id else None,
            )
            assert response.status == status, (body_id, header_id, query_id, response.body)
    finally:
        _post(daemon, f"/dashboard/api/jobs/{job_id}/answer", {
            "answer": "done", "question_id": _get(daemon, f"/dashboard/api/jobs/{job_id}")["pending_question"]["question_id"],
        })
        asking.join(30)
    assert results[0].json() == {"answer": "done"}


@pytest.mark.asyncio
async def test_ask_route_waits_for_the_configured_ask_timeout(daemon: Any, tmp_path: Path) -> None:
    daemon.stop()
    config = daemon.config_path.read_text(encoding="utf-8")
    daemon.config_path.write_text(config.replace("ask_timeout_s = 15", "ask_timeout_s = 2"), encoding="utf-8")
    daemon.start()
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        _job_id, token = await bb_open_host_job(daemon, session, root)

    started = time.monotonic()
    response = bb_worker_post(daemon, "/ask", {"token": token, "question": "q"}, timeout=30)

    assert 1.5 < time.monotonic() - started < 12, response.body
    assert response.status == 200, response.body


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


def test_get_live_empty_and_non_running(daemon: Any, tmp_path: Path) -> None:
    body = _get(daemon, "/dashboard/api/live")
    assert set(body) == {"generated_at", "counts", "jobs"}
    assert datetime.fromisoformat(body["generated_at"]).utcoffset() == timedelta(0)
    assert (body["counts"], body["jobs"]) == ({"queued": 0, "running": 0}, [])

    _project(daemon, "proj-1", tmp_path / "proj")
    _job(daemon, "job-queued", "proj-1")
    _job(daemon, "job-done", "proj-1", state="succeeded")

    body = _get(daemon, "/dashboard/api/live")
    assert (body["counts"], body["jobs"]) == ({"queued": 1, "running": 0}, [])


def test_get_live_running_jobs_steps_output_and_ordering(daemon: Any, tmp_path: Path) -> None:
    one = _project(daemon, "p1", tmp_path / "one")
    _project(daemon, "p2", tmp_path / "two")
    for job_id, project_id, agent, started in (
        ("job-late", "p2", "reviewer", "2026-12-08T10:02:00+00:00"),
        ("job-tie-b", "p1", "worker", "2026-12-08T10:01:00+00:00"),
        ("job-tie-a", "p1", "advise", "2026-12-08T10:01:00+00:00"),
    ):
        _job(
            daemon, job_id, project_id, agent=agent, state="running", plan_json='{"secret":"hidden"}',
            started_at=started, updated_at=started, pgid=4321,
        )
    # Two attempts: the live row holds the target, model, and steps of the latest one.
    steps = [{"title": "Read files", "status": "done"}, {"title": "Run tests", "status": "in_progress"}]
    _attempt(
        daemon, "job-tie-a", "old-target", state="failed", model="old-model",
        steps=json.dumps([{"title": "Old step", "status": "failed"}]),
    )
    _attempt(
        daemon, "job-tie-a", "target-main", seq=2, reason="fallback", state="running", model="gpt-5",
        steps=json.dumps(steps),
    )
    events = [
        {"kind": "text", "ts": 1001, "data": "e1"},
        {"kind": "text", "ts": 1002, "data": "e2"},
        {"kind": "text", "ts": 1003, "data": "plain string"},
        {"kind": "tool", "data": {"name": "bash", "ok": True}},
        {"kind": "status", "ts": 1005, "data": [1, 2]},
    ]
    _stream(daemon, "job-tie-a", _lines(events) + b'{"kind": "text", "data": "uncommitted', len(events))

    body = _get(daemon, "/dashboard/api/live")

    assert body["counts"] == {"queued": 0, "running": 3}
    assert _ids(body) == ["job-tie-a", "job-tie-b", "job-late"]
    assert_no_forbidden_keys(body)
    first, second = body["jobs"][:2]
    assert set(first) == {
        "id", "state", "agent", "profile", "target", "model", "project_root",
        "started_at", "updated_at", "steps", "pending_question", "events_committed", "latest",
    }
    assert (first["state"], first["agent"], first["profile"]) == ("running", "advise", "balanced")
    assert (first["target"], first["model"], first["project_root"]) == ("target-main", "gpt-5", one)
    assert first["started_at"] == first["updated_at"] == "2026-12-08T10:01:00+00:00"
    assert first["steps"] == steps
    assert first["pending_question"] is False
    assert first["events_committed"] == 5
    assert first["latest"] == [
        {"seq": 3, "ts": 1003, "kind": "text", "text": "plain string"},
        {"seq": 4, "ts": None, "kind": "tool", "text": '{"name":"bash","ok":true}'},
        {"seq": 5, "ts": 1005, "kind": "status", "text": "[1,2]"},
    ]
    assert (second["target"], second["model"], second["steps"]) == ("", None, None)
    assert (second["events_committed"], second["latest"]) == (0, [])


def test_get_live_caps_at_50_jobs_while_counts_report_all(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    for index in range(51):
        _job(daemon, f"job-{index:02d}", "p1", state="running", started_at=f"2026-12-08T10:00:{index:02d}+00:00")
    for index in range(2):
        _job(daemon, f"queued-{index}", "p1")

    body = _get(daemon, "/dashboard/api/live")

    assert body["counts"] == {"queued": 2, "running": 51}
    assert _ids(body) == [f"job-{index:02d}" for index in range(50)]


def test_get_live_missing_or_unreadable_transcript_returns_empty_latest(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    for job_id, count in (("job-missing", 4), ("job-unreadable", 2)):
        _job(daemon, job_id, "p1", state="running", events_committed=count)
    (daemon.home / "streams" / "job-unreadable.jsonl").mkdir(parents=True)

    by_id = {row["id"]: row for row in _get(daemon, "/dashboard/api/live")["jobs"]}

    assert (by_id["job-missing"]["events_committed"], by_id["job-missing"]["latest"]) == (4, [])
    assert (by_id["job-unreadable"]["events_committed"], by_id["job-unreadable"]["latest"]) == (2, [])


def test_get_live_truncates_event_text_to_200_chars(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    _job(daemon, "job-long", "p1", state="running")
    long_text, long_dict = "a" * 250, {"message": "b" * 250}
    events = [{"kind": "text", "ts": 1, "data": long_text}, {"kind": "json", "ts": 2, "data": long_dict}]
    _stream(daemon, "job-long", _lines(events), 2)

    latest = _get(daemon, "/dashboard/api/live")["jobs"][0]["latest"]

    assert [item["text"] for item in latest] == [long_text[:200], json.dumps(long_dict, separators=(",", ":"))[:200]]


# ---- overview and Coordinator progress ----------------------------------------------------------------------------


def test_overview_contract_active_order_counts_deadlines_and_steps(daemon: Any, tmp_path: Path) -> None:
    one = _project(daemon, "p1", tmp_path / "one")
    two = _project(daemon, "p2", tmp_path / "two")
    t1, t2, t3 = (f"2026-12-08T08:{minute}:00+00:00" for minute in ("00", "05", "10"))

    def selection(targets: list[str], timeout_s: int) -> str:
        return json.dumps({"selection": {"targets": targets, "timeout_s": timeout_s}, "targets": []})

    # A queued job with a timeout and no attempt has no deadline.
    _job(
        daemon, "job-a-queued", "p1", agent="worker", profile="base", prompt="queued prompt",
        plan_json=selection(["t1"], 600), created_at=t1,
    )
    # The deadline counts from the start of the latest attempt, not of the job.
    _job(
        daemon, "job-b-running", "p2", agent="review", profile="strict", prompt="running prompt",
        plan_json=selection(["t1", "t2"], 300), state="running", created_at=t2,
        started_at="2026-12-08T08:06:00+00:00",
    )
    _job(
        daemon, "job-c-zero-timeout", "p1", profile="base", plan_json=selection(["t1"], 0), state="running",
        created_at=t2, started_at="2026-12-08T08:07:00+00:00",
    )
    _job(daemon, "job-d-no-plan", "p1", profile="base", state="running", created_at=t3, started_at=t3)
    _job(daemon, "job-done", "p1", state="succeeded", created_at=t3, finished_at=t3)
    steps = [
        {"title": "Read code", "status": "done"},
        {"title": "Run tests", "status": "in_progress"},
        {"title": "Write report", "status": "pending"},
    ]
    # Seq 2 goes in first, so the latest seq decides.
    _attempt(
        daemon, "job-b-running", "t2", seq=2, reason="fallback", backend="codex", state="running",
        started_at="2026-12-08T08:09:00+00:00", steps=json.dumps(steps),
    )
    _attempt(daemon, "job-b-running", "t1", backend="claude", state="failed", started_at="2026-12-08T08:06:00+00:00")
    _attempt(daemon, "job-c-zero-timeout", "t1", state="running", started_at="2026-12-08T08:07:00+00:00")
    _attempt(daemon, "job-d-no-plan", "t1", state="running", started_at=t3)

    body = _get(daemon, "/dashboard/api/overview")

    assert set(body) == {"now", "counts", "active", "recent_failures", "coordinator_progress"}
    assert body["coordinator_progress"] == []
    now = datetime.fromisoformat(body["now"])
    since = datetime.fromisoformat(body["recent_failures"]["since"])
    assert now.utcoffset() == since.utcoffset() == timedelta(0)
    assert now - since == timedelta(hours=24)
    assert body["counts"] == {"running": 3, "queued": 1}
    assert _ids(body, "active") == ["job-a-queued", "job-b-running", "job-c-zero-timeout", "job-d-no-plan"]
    by_id = {item["id"]: item for item in body["active"]}
    assert by_id["job-a-queued"] == {
        "id": "job-a-queued", "state": "queued", "agent": "worker", "title": "queued prompt", "profile": "base",
        "target": "", "effective_reasoning": "", "project_root": one, "repo_root": None, "branch": None,
        "created_at": t1, "started_at": None, "attempt_seq": None, "attempt_started_at": None, "timeout_s": 600,
        "deadline_at": None, "steps": None, "pending_question": None,
    }
    assert by_id["job-b-running"] == {
        "id": "job-b-running", "state": "running", "agent": "review", "title": "running prompt", "profile": "strict",
        "target": "t2", "effective_reasoning": "", "project_root": two, "repo_root": None, "branch": None,
        "created_at": t2, "started_at": "2026-12-08T08:06:00+00:00", "attempt_seq": 2,
        "attempt_started_at": "2026-12-08T08:09:00+00:00", "timeout_s": 300,
        "deadline_at": "2026-12-08T08:14:00+00:00", "steps": {"done": 1, "total": 3, "current": "Run tests"},
        "pending_question": None,
    }
    for job_id, timeout_s in (("job-c-zero-timeout", 0), ("job-d-no-plan", 0)):
        assert (by_id[job_id]["timeout_s"], by_id[job_id]["deadline_at"]) == (timeout_s, None), job_id
    assert (by_id["job-c-zero-timeout"]["steps"], by_id["job-c-zero-timeout"]["pending_question"]) == (None, None)
    assert (body["recent_failures"]["count"], body["recent_failures"]["jobs"]) == (0, [])
    assert_no_forbidden_keys(body)


def test_overview_recent_failures_window_limit_and_full_count(daemon: Any, tmp_path: Path) -> None:
    _project(daemon, "p1", tmp_path / "p1")
    now = datetime.now(UTC)

    def add(job_id: str, state: str, age: timedelta, target: str, kind: str | None) -> None:
        finished = (now - age).isoformat()
        _job(
            daemon, job_id, "p1", agent="worker", profile="base", session=job_id, state=state, failure_kind=kind,
            finished_at=finished, updated_at=finished,
        )
        _attempt(daemon, job_id, target, state=state, failure_kind=kind, started_at=finished, finished_at=finished)

    for index in range(12):
        add(f"fail-in-{index:02d}", "failed", timedelta(minutes=10 + index * 30), f"tgt-{index:02d}", "transient")
    for index, hours in enumerate((25, 48)):
        add(f"fail-out-{index}", "failed", timedelta(hours=hours), "tgt-old", "target_fatal")
    for job_id, state in (("ok-recent", "succeeded"), ("cancel-recent", "cancelled")):
        add(job_id, state, timedelta(minutes=5), "tgt-ok", None)

    failures = _get(daemon, "/dashboard/api/overview")["recent_failures"]

    assert failures["count"] == 12
    assert _ids(failures) == [f"fail-in-{index:02d}" for index in range(10)]
    for item in failures["jobs"]:
        assert set(item) == {
            "id", "agent", "target", "failure_kind", "finished_at", "project_root", "repo_root", "title", "error_head",
        }
    newest = failures["jobs"][0]
    assert (newest["agent"], newest["target"], newest["failure_kind"]) == ("worker", "tgt-00", "transient")


@pytest.mark.asyncio
async def test_overview_maps_jobs_and_coordinator_progress_to_repositories_and_closes_a_card(
    daemon: Any, tmp_path: Path,
) -> None:
    repo = _repository(tmp_path / "repo-map", "main")
    linked, detached = repo / ".worktrees" / "phase-05", repo / ".worktrees" / "detached"
    _git(repo, "worktree", "add", "-b", "refract/plan/phase-05", str(linked))
    _git(repo, "worktree", "add", "--detach", str(detached))
    main_root = _project(daemon, "p-main", repo)
    linked_root = _project(daemon, "p-linked", linked)
    detached_root = detached.resolve().as_posix()
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    _job(daemon, "j-main", "p-main", state="running")
    _job(daemon, "j-worktree", "p-linked", state="running")

    async with daemon.mcp_session() as session:
        for path in (repo, detached, elsewhere):
            await bb_call(session, "publish_progress", {
                "path": str(path), "title": path.name,
                "steps": [{"title": "Phase 5", "status": "in_progress"}],
            })

    def mapped() -> dict[str, Any] | None:
        body = _get(daemon, "/dashboard/api/overview")
        cards = body["coordinator_progress"]
        done = all(job["repo_root"] for job in body["active"]) and all(card["main_repo_root"] for card in cards)
        return body if done else None

    body = _until(mapped)
    jobs = {job["id"]: (job["project_root"], job["repo_root"], job["branch"]) for job in body["active"]}
    assert jobs == {
        "j-main": (main_root, main_root, "main"),
        "j-worktree": (linked_root, main_root, "refract/plan/phase-05"),
    }
    cards = {card["repo_root"]: card for card in body["coordinator_progress"]}
    assert (cards[main_root]["main_repo_root"], cards[main_root]["branch"]) == (main_root, "main")
    assert cards[detached_root]["branch"] is None
    # A directory outside every repository is its own root and has no branch.
    assert cards[elsewhere.resolve().as_posix()]["branch"] is None

    close = {"repo_root": main_root, "updated_at": cards[main_root]["updated_at"]}
    assert _post(daemon, "/dashboard/api/progress/close", {**close, "updated_at": "2026-12-14T00:00:00+00:00"}) == {
        "closed": False,
    }
    assert _post(daemon, "/dashboard/api/progress/close", close) == {"closed": True}
    assert main_root not in [card["repo_root"] for card in _get(daemon, "/dashboard/api/overview")["coordinator_progress"]]


@pytest.mark.asyncio
async def test_publish_progress_signals_the_event_stream_and_shows_in_the_overview(
    daemon: Any, tmp_path: Path,
) -> None:
    root = bb_project(tmp_path)
    stream = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=30)
    try:
        stream.request("GET", "/dashboard/api/events")
        frames = stream.getresponse()
        assert frames.readline() == b": connected\n"
        async with daemon.mcp_session() as session:
            await bb_call(session, "publish_progress", {
                "path": str(root), "title": "Phase 3",
                "steps": [{"title": "Step 1", "status": "done"}, {"title": "Step 2", "status": "in_progress"}],
            })
        line = b""
        while not line.startswith(b"data: "):
            line = frames.readline()
            assert line, "the event stream ended"
    finally:
        stream.close()
    assert json.loads(line.removeprefix(b"data: ")) == {"job_id": "", "kind": "progress"}

    [card] = _get(daemon, "/dashboard/api/overview")["coordinator_progress"]
    assert (card["repo_root"], card["title"], card["finished_at"]) == (root.resolve().as_posix(), "Phase 3", None)


# ---- the daemon of tests/contract/conftest.py with a board and a host job ------------------------------------------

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
    for query in ("tz_offset_minutes=1441", "tz_offset_minutes=-1441", "tz_offset_minutes=999999999999"):
        rejected = daemon.http_request("GET", f"/dashboard/api/stats?{query}")
        assert rejected.status == 400, query
        assert rejected.json()["error"] == "tz_offset_minutes must be an integer between -1440 and 1440", query


@pytest.mark.asyncio
async def test_daemon_stats_counts_a_closed_host_job_as_a_job_without_token_data(daemon: Any, tmp_path: Any) -> None:
    root = bb_project(tmp_path)
    async with daemon.mcp_session() as session:
        await bb_seed_board(session, root)
        job_id, _token = await bb_open_host_job(daemon, session, root)
        bb_close_host_job(daemon, job_id, "succeeded", "done")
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
