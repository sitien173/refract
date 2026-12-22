"""Tests for POST /steps, refract update-steps, and steps exposure across APIs."""

from __future__ import annotations

import json
import logging
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Self

import pytest
from starlette.applications import Starlette

from refract.api.http.common import DashboardState
from refract.api.http.routes import register_dashboard_routes
from refract.scheduling.asks import AskRegistry
from refract.scheduling.hub import KINDS, Hub
from refract.store.database import Database
from tests.test_dashboard_api import api_request


def _setup_running_attempt(
    tmp_path: Path, job_id: str = "job-1"
) -> tuple[Starlette, Database, Hub, AskRegistry, int, str]:
    db = Database(tmp_path / "refract.db")
    db.upsert_project(project_id="proj", root=str(tmp_path))
    db.create_job(
        job_id=job_id,
        project_id="proj",
        agent="worker",
        profile="balanced",
        prompt="work",
        plan_json="{}",
        session="main",
        fresh=True,
    )
    db.start_job(job_id)
    attempt_id = db.begin_attempt(job_id, "primary", "initial")
    assert attempt_id is not None
    hub = Hub()
    registry = AskRegistry(db, hub)
    token = registry.issue_token(job_id, attempt_id=attempt_id)
    runtime = SimpleNamespace(
        database=db,
        hub=hub,
        ask_registry=registry,
        config=SimpleNamespace(ask_timeout_s=17),
    )
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=runtime)))
    return app, db, hub, registry, attempt_id, token


def _stored_steps(db: Database, attempt_id: int) -> Any:
    row = db._connection.execute(
        "SELECT steps FROM attempts WHERE id=?", (attempt_id,)
    ).fetchone()
    assert row is not None
    return None if row["steps"] is None else json.loads(row["steps"])


@pytest.mark.asyncio
async def test_hub_includes_steps_kind() -> None:
    assert "steps" in KINDS
    hub = Hub()
    with hub.subscribe({"job-1"}) as sub:
        hub.publish("job-1", "steps")
        assert await sub.wait(1.0)
        assert sub.drain() == [("job-1", "steps")]


@pytest.mark.asyncio
async def test_post_steps_updates_running_attempt_and_publishes_event(tmp_path: Path) -> None:
    app, db, hub, _registry, attempt_id, token = _setup_running_attempt(tmp_path)
    try:
        steps = [
            {"title": "Read target files", "status": "done"},
            {"title": "Kiểm tra bước 2 日本語", "status": "in_progress"},
            {"title": "a" * 80, "status": "pending"},
            {"title": "Skip optional check", "status": "skipped"},
            {"title": "Handle failed attempt", "status": "failed"},
        ]
        with hub.subscribe({"job-1"}) as sub:
            status, body, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": token, "steps": steps}).encode("utf-8"),
            )
            assert status == 200
            assert body == {"ok": True}
            assert await sub.wait(1.0)
            assert sub.drain() == [("job-1", "steps")]

        assert _stored_steps(db, attempt_id) == steps
        assert db.job_steps("job-1") == steps

        max_steps = [{"title": f"Step {i}", "status": "pending"} for i in range(1, 13)]
        with hub.subscribe({"job-1"}) as sub:
            status, body, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": token, "steps": max_steps}).encode("utf-8"),
            )
            assert status == 200
            assert await sub.wait(1.0)
            assert sub.drain() == [("job-1", "steps")]

        assert _stored_steps(db, attempt_id) == max_steps
        assert db.job_steps("job-1") == max_steps
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_steps_unchanged_list_skips_write_and_event(tmp_path: Path) -> None:
    app, db, hub, _registry, attempt_id, token = _setup_running_attempt(tmp_path)
    try:
        with db._connection:
            db._connection.execute("CREATE TABLE update_log (attempt_id INTEGER)")
            db._connection.execute(
                "CREATE TRIGGER log_attempt_updates AFTER UPDATE ON attempts "
                "BEGIN INSERT INTO update_log VALUES (NEW.id); END"
            )

        steps = [
            {"title": "Write tests", "status": "done"},
            {"title": "Implement route", "status": "in_progress"},
        ]
        payload = json.dumps({"token": token, "steps": steps}).encode("utf-8")

        with hub.subscribe({"job-1"}) as sub:
            status, _, _ = await api_request(app, "/steps", method="POST", body=payload)
            assert status == 200
            assert await sub.wait(1.0)
            assert sub.drain() == [("job-1", "steps")]
            sub.clear()

            status, _, _ = await api_request(app, "/steps", method="POST", body=payload)
            assert status == 200
            assert not await sub.wait(0.05)
            assert sub.drain() == []

        writes = db._connection.execute("SELECT COUNT(*) FROM update_log").fetchone()[0]
        assert writes == 1
        assert _stored_steps(db, attempt_id) == steps

        updated = [
            {"title": "Write tests", "status": "done"},
            {"title": "Implement route", "status": "done"},
        ]
        with hub.subscribe({"job-1"}) as sub:
            status, _, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": token, "steps": updated}).encode("utf-8"),
            )
            assert status == 200
            assert await sub.wait(1.0)
            assert sub.drain() == [("job-1", "steps")]

        writes = db._connection.execute("SELECT COUNT(*) FROM update_log").fetchone()[0]
        assert writes == 2
        assert _stored_steps(db, attempt_id) == updated
    finally:
        db.close()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "raw_body",
    [
        b"",
        b"{bad-json",
        b"\xff\xfe",
        b"[]",
        lambda _tok: {"steps": [{"title": "A", "status": "pending"}]},
        lambda _tok: {"token": "", "steps": [{"title": "A", "status": "pending"}]},
        lambda _tok: {"token": 123, "steps": [{"title": "A", "status": "pending"}]},
        lambda tok: {"token": tok},
        lambda tok: {"token": tok, "steps": "not-a-list"},
        lambda tok: {"token": tok, "steps": []},
        lambda tok: {
            "token": tok,
            "steps": [{"title": f"Step {i}", "status": "pending"} for i in range(13)],
        },
        lambda tok: {"token": tok, "steps": ["not-an-object"]},
        lambda tok: {
            "token": tok,
            "steps": [{"title": "A", "status": "pending", "extra": True}],
        },
        lambda tok: {"token": tok, "steps": [{"title": "A"}]},
        lambda tok: {"token": tok, "steps": [{"title": "A", "status": "running"}]},
        lambda tok: {"token": tok, "steps": [{"title": "A", "status": 1}]},
        lambda tok: {"token": tok, "steps": [{"status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": 123, "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "   ", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "a" * 81, "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "line1\nline2", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "trailing\n", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "cr\rhere", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "tab\there", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "nul\x00here", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "esc\x1bhere", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "del\x7fhere", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "c1\x85here", "status": "pending"}]},
        lambda tok: {"token": tok, "steps": [{"title": "ls\u2028here", "status": "pending"}]},
    ],
    ids=[
        "empty_body",
        "bad_json",
        "bad_utf8",
        "non_object_json",
        "missing_token",
        "empty_token",
        "non_string_token",
        "missing_steps",
        "non_list_steps",
        "zero_steps",
        "thirteen_steps",
        "non_dict_step",
        "extra_step_key",
        "missing_status",
        "unknown_status",
        "non_string_status",
        "missing_title",
        "non_string_title",
        "empty_title",
        "whitespace_title",
        "title_over_80",
        "title_newline",
        "title_trailing_newline",
        "title_carriage_return",
        "title_tab",
        "title_nul",
        "title_escape",
        "title_del",
        "title_c1_control",
        "title_line_separator",
    ],
)
async def test_post_steps_rejects_invalid_inputs_with_400(tmp_path: Path, raw_body: Any) -> None:
    app, db, hub, _registry, attempt_id, token = _setup_running_attempt(tmp_path)
    try:
        body_bytes = (
            raw_body
            if isinstance(raw_body, bytes)
            else json.dumps(raw_body(token)).encode("utf-8")
        )
        with hub.subscribe({"job-1"}) as sub:
            status, body, _ = await api_request(app, "/steps", method="POST", body=body_bytes)
            assert status == 400
            assert body["code"] == "invalid_request"
            assert token not in json.dumps(body)
            assert sub.drain() == []
        assert _stored_steps(db, attempt_id) is None
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_steps_rejects_unknown_revoked_and_unbound_tokens_with_403(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    caplog.set_level(logging.DEBUG)
    app, db, hub, registry, attempt_id, token = _setup_running_attempt(tmp_path)
    try:
        steps = [{"title": "Check auth", "status": "in_progress"}]

        for bad_token in ("unknown-secret-token", "未知"):
            status, body, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": bad_token, "steps": steps}).encode("utf-8"),
            )
            assert status == 403
            assert body["code"] == "forbidden"
            assert bad_token not in json.dumps(body)

        unbound_token = registry.issue_token("job-unbound")
        status, body, _ = await api_request(
            app,
            "/steps",
            method="POST",
            body=json.dumps({"token": unbound_token, "steps": steps}).encode("utf-8"),
        )
        assert status == 403
        assert body["code"] == "forbidden"
        assert unbound_token not in json.dumps(body)

        registry.revoke_token("job-1")
        with hub.subscribe({"job-1"}) as sub:
            status, body, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": token, "steps": steps}).encode("utf-8"),
            )
            assert status == 403
            assert body["code"] == "forbidden"
            assert token not in json.dumps(body)
            assert sub.drain() == []

        assert _stored_steps(db, attempt_id) is None
        for secret in (token, unbound_token, "unknown-secret-token"):
            assert secret not in caplog.text
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_steps_rejects_non_running_attempt_with_403_and_changes_nothing(
    tmp_path: Path,
) -> None:
    app, db, hub, registry, attempt_1, token_1 = _setup_running_attempt(tmp_path)
    try:
        initial_steps = [{"title": "Attempt one step", "status": "in_progress"}]
        status, _, _ = await api_request(
            app,
            "/steps",
            method="POST",
            body=json.dumps({"token": token_1, "steps": initial_steps}).encode("utf-8"),
        )
        assert status == 200

        db.finish_attempt(
            attempt_1, "failed", failure_kind="transient", replay_safe=True, duration_ms=10
        )
        attempt_2 = db.begin_attempt("job-1", "primary", "retry")
        assert attempt_2 is not None and attempt_2 != attempt_1

        # Even if an old token pointing to attempt 1 were still present, SQL state='running' rejects it.
        stale_token = registry.issue_token("job-1", attempt_id=attempt_1)
        late_steps = [{"title": "Late write", "status": "done"}]
        with hub.subscribe({"job-1"}) as sub:
            for candidate in (late_steps, initial_steps):
                status, body, _ = await api_request(
                    app,
                    "/steps",
                    method="POST",
                    body=json.dumps({"token": stale_token, "steps": candidate}).encode("utf-8"),
                )
                assert status == 403
                assert body["code"] == "forbidden"
            assert sub.drain() == []

        assert _stored_steps(db, attempt_1) == initial_steps
        assert _stored_steps(db, attempt_2) is None

        # After the job finishes, attempt 2 is also non-running and rejects updates.
        token_2 = registry.issue_token("job-1", attempt_id=attempt_2)
        db.finish_job("job-1", "succeeded", target="primary")
        with hub.subscribe({"job-1"}) as sub:
            status, body, _ = await api_request(
                app,
                "/steps",
                method="POST",
                body=json.dumps({"token": token_2, "steps": late_steps}).encode("utf-8"),
            )
            assert status == 403
            assert body["code"] == "forbidden"
            assert sub.drain() == []
        assert _stored_steps(db, attempt_2) is None
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_steps_rejects_non_loopback_and_foreign_host(tmp_path: Path) -> None:
    app, db, _hub, _registry, _attempt_id, token = _setup_running_attempt(tmp_path)
    try:
        payload = json.dumps(
            {"token": token, "steps": [{"title": "Step 1", "status": "pending"}]}
        ).encode("utf-8")

        status, body, _ = await api_request(
            app, "/steps", method="POST", client_host="192.0.2.10", body=payload
        )
        assert status == 403
        assert body["code"] == "forbidden"

        status, body, _ = await api_request(
            app,
            "/steps",
            method="POST",
            headers=(("Host", "attacker.example"),),
            body=payload,
        )
        assert status == 403
        assert body["code"] == "forbidden"
    finally:
        db.close()


@pytest.mark.asyncio
async def test_post_steps_returns_503_when_runtime_inactive() -> None:
    app = Starlette(routes=register_dashboard_routes(DashboardState(runtime=None)))
    status, body, _ = await api_request(
        app,
        "/steps",
        method="POST",
        body=b'{"token":"tok","steps":[{"title":"Step 1","status":"pending"}]}',
    )
    assert status == 503
    assert body["code"] == "runtime_unavailable"


def _stdin_bytes(data: bytes) -> Any:
    import io

    # Use ASCII on the text wrapper so reading sys.stdin.read() on UTF-8 bytes fails,
    # proving the CLI reads sys.stdin.buffer and decodes UTF-8 directly (Windows-safe).
    return io.TextIOWrapper(io.BytesIO(data), encoding="ascii")


@pytest.mark.parametrize(
    ("ask_url", "expected_url"),
    [
        ("http://127.0.0.1:8765/ask", "http://127.0.0.1:8765/steps"),
        ("http://127.0.0.1:8765/ask/", "http://127.0.0.1:8765/steps"),
        ("http://[::1]:9000/ask", "http://[::1]:9000/steps"),
    ],
    ids=["ipv4", "trailing_slash", "ipv6"],
)
def test_cli_update_steps_posts_utf8_stdin_and_exits_zero(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    ask_url: str,
    expected_url: str,
) -> None:
    import sys

    from refract import cli

    captured: dict[str, Any] = {}
    steps = [
        {"title": "Kiểm tra bước 1", "status": "done"},
        {"title": "Deploy 日本語", "status": "in_progress"},
    ]

    class FakeResponse:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_exc: object) -> None:
            return None

        def read(self) -> bytes:
            return b'{"ok":true}'

    def fake_urlopen(request: Any, timeout: float | None = None) -> FakeResponse:
        captured["url"] = request.full_url
        captured["method"] = request.get_method()
        captured["content_type"] = request.get_header("Content-type")
        captured["payload"] = json.loads(request.data.decode("utf-8"))
        captured["timeout"] = timeout
        return FakeResponse()

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    monkeypatch.setenv("REFRACT_ASK_URL", ask_url)
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "secret-worker-token")
    monkeypatch.setattr(
        sys,
        "stdin",
        _stdin_bytes(json.dumps({"steps": steps}, ensure_ascii=False).encode("utf-8")),
    )

    with pytest.raises(SystemExit) as exc_info:
        cli.main(["update-steps"])

    assert exc_info.value.code == 0
    out = capsys.readouterr()
    assert out.out == ""
    assert out.err == ""
    assert captured["url"] == expected_url
    assert captured["method"] == "POST"
    assert captured["content_type"] == "application/json"
    assert captured["payload"] == {"token": "secret-worker-token", "steps": steps}
    assert captured["timeout"] is not None and captured["timeout"] > 0


@pytest.mark.parametrize(
    ("env", "stdin_data", "urlopen_error"),
    [
        ({"REFRACT_ASK_TOKEN": "tok-secret"}, b'{"steps":[{"title":"A","status":"done"}]}', None),
        ({"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask"}, b'{"steps":[{"title":"A","status":"done"}]}', None),
        (
            {"REFRACT_ASK_URL": "not-a-url", "REFRACT_ASK_TOKEN": "tok-secret"},
            b'{"steps":[{"title":"A","status":"done"}]}',
            None,
        ),
        (
            {"REFRACT_ASK_URL": "file:///etc/passwd", "REFRACT_ASK_TOKEN": "tok-secret"},
            b'{"steps":[{"title":"A","status":"done"}]}',
            None,
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b"\xff\xfe",
            None,
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b"{bad-json",
            None,
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b"[]",
            None,
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b"{}",
            None,
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b'{"steps":[]}',
            ("http", 400, b'{"error":"steps must be a list of 1 to 12 items","code":"invalid_request"}'),
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b'{"steps":[{"title":"A","status":"done"}]}',
            ("http", 403, b'{"error":"Forbidden tok-secret","code":"forbidden"}'),
        ),
        (
            {"REFRACT_ASK_URL": "http://127.0.0.1:8765/ask", "REFRACT_ASK_TOKEN": "tok-secret"},
            b'{"steps":[{"title":"A","status":"done"}]}',
            ("url", 0, b""),
        ),
    ],
    ids=[
        "missing_url",
        "missing_token",
        "invalid_url",
        "non_http_url",
        "invalid_utf8",
        "bad_json",
        "non_object_json",
        "missing_steps_key",
        "http_400",
        "http_403_redacts_token",
        "connection_failed",
    ],
)
def test_cli_update_steps_errors_print_to_stderr_and_exit_one(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    env: dict[str, str],
    stdin_data: bytes,
    urlopen_error: tuple[str, int, bytes] | None,
) -> None:
    import io
    import sys
    from urllib.error import HTTPError, URLError

    from refract import cli

    monkeypatch.delenv("REFRACT_ASK_URL", raising=False)
    monkeypatch.delenv("REFRACT_ASK_TOKEN", raising=False)
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setattr(sys, "stdin", _stdin_bytes(stdin_data))

    def fake_urlopen(request: Any, timeout: float | None = None) -> Any:
        assert urlopen_error is not None
        kind, code, body = urlopen_error
        if kind == "http":
            raise HTTPError(request.full_url, code, "error", {}, io.BytesIO(body))
        raise URLError("refused")

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)

    with pytest.raises(SystemExit) as exc_info:
        cli.main(["update-steps"])

    assert exc_info.value.code == 1
    out = capsys.readouterr()
    assert out.out == ""
    assert out.err.strip() != ""
    assert "tok-secret" not in out.err


def test_cli_update_steps_with_job_uses_daemon_json_and_the_token_file(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    import io
    import sys

    from refract import cli
    from tests.test_board_cli import HOST_TOKEN, host_job

    job = host_job(monkeypatch, tmp_path, port=9456)
    steps = [{"title": "Read files", "status": "in_progress"}]
    seen: dict[str, Any] = {}

    def fake_urlopen(request: Any, timeout: float | None = None) -> Any:
        seen.update(url=request.full_url, payload=json.loads(request.data.decode("utf-8")))
        return io.BytesIO(b'{"ok":true}')

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    monkeypatch.setattr(sys, "stdin", _stdin_bytes(json.dumps({"steps": steps}).encode("utf-8")))
    with pytest.raises(SystemExit) as exc_info:
        cli.main(["update-steps", "--job", job])
    assert exc_info.value.code == 0
    assert seen["url"] == "http://127.0.0.1:9456/steps"
    assert seen["payload"] == {"token": HOST_TOKEN, "steps": steps}
    out = capsys.readouterr()
    assert (out.out, out.err) == ("", "")


@pytest.mark.parametrize("failure", ["bad_id", "missing_file", "non_loopback"])
def test_cli_update_steps_with_job_errors_exit_one_without_a_request_or_the_token(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], tmp_path: Path, failure: str
) -> None:
    import sys

    from refract import cli
    from tests.test_board_cli import HOST_TOKEN, host_job

    job = host_job(
        monkeypatch, tmp_path, host="192.0.2.10" if failure == "non_loopback" else "127.0.0.1", write=failure != "missing_file",
    )
    calls: list[object] = []
    monkeypatch.setattr(cli, "urlopen", lambda *args, **kwargs: calls.append(args))
    monkeypatch.setattr(sys, "stdin", _stdin_bytes(b'{"steps":[{"title":"A","status":"done"}]}'))
    with pytest.raises(SystemExit) as exc_info:
        cli.main(["update-steps", "--job", "a/" + job if failure == "bad_id" else job])
    assert exc_info.value.code == 1
    out = capsys.readouterr()
    assert calls == []
    assert out.out == ""
    assert out.err.strip()
    assert HOST_TOKEN not in out.err
    assert "env-decoy-token" not in out.err


@pytest.mark.asyncio
async def test_fake_worker_cli_runs_refract_update_steps_during_job(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import asyncio
    import os
    import sys
    from dataclasses import replace

    import uvicorn

    from refract.config import TargetConfig
    from refract.runtime import Runtime
    from tests.cli_stub import FAKE_CLI
    from tests.launchers import install_launcher
    from tests.orchestration_helpers import config, register_project, repository

    expected_steps = [
        {"title": "Kiểm tra đầu vào", "status": "done"},
        {"title": "Run checks", "status": "done"},
    ]
    cli_config = tmp_path / "fake-claude.json"
    cli_config.write_text(
        json.dumps(
            {
                "name": "claude",
                "update_steps": [
                    {
                        "steps": [
                            {"title": "Kiểm tra đầu vào", "status": "in_progress"},
                            {"title": "Run checks", "status": "pending"},
                        ]
                    },
                    {"steps": expected_steps},
                ],
                "lines": [
                    json.dumps(
                        {
                            "type": "result",
                            "subtype": "success",
                            "result": "worker finished",
                            "session_id": "sess-steps-1",
                        }
                    )
                ],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "claude", FAKE_CLI, [str(cli_config)])
    monkeypatch.setenv(
        "PATH",
        f"{bin_dir}{os.pathsep}{Path(sys.executable).parent}{os.pathsep}{os.environ.get('PATH', '')}",
    )

    state = DashboardState()
    app = Starlette(routes=register_dashboard_routes(state))
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    server.install_signal_handlers = lambda: None
    serve_task = asyncio.create_task(server.serve())
    try:
        while not server.started:
            await asyncio.sleep(0.01)
        port = server.servers[0].sockets[0].getsockname()[1]

        root = repository(tmp_path)
        home = tmp_path / "home"
        home.mkdir()
        cfg = replace(
            config(home, targets=(TargetConfig(id="primary", backend="claude"),)),
            host="127.0.0.1",
            port=port,
        )
        runtime = Runtime(cfg)
        state.runtime = runtime
        await runtime.start()
        try:
            project = register_project(runtime, str(root))
            submission = await runtime.submit(project.id, "worker", "run steps")
            job = await runtime.wait(submission.job_id, 15)
            assert job.state == "succeeded"
            assert runtime.database.job_steps(job.id) == expected_steps
        finally:
            await runtime.close()
    finally:
        server.should_exit = True
        await serve_task


@pytest.mark.asyncio
async def test_fake_worker_job_exposes_steps_in_mcp_wait_and_job_detail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import asyncio
    import os
    import sys
    from dataclasses import replace

    import uvicorn

    from refract.api.mcp import tools
    from refract.config import TargetConfig
    from refract.runtime import Runtime
    from tests.cli_stub import FAKE_CLI
    from tests.launchers import install_launcher
    from tests.orchestration_helpers import config, register_project, repository
    from tests.test_mcp_schema_contract import JOB_KEYS, WAIT_JOB_KEYS, WAIT_KEYS

    expected_steps = [
        {"title": "Inspect codebase", "status": "done"},
        {"title": "Verify build", "status": "done"},
    ]
    cli_config = tmp_path / "fake-claude-mcp.json"
    cli_config.write_text(
        json.dumps(
            {
                "name": "claude",
                "update_steps": {"steps": expected_steps},
                "lines": [
                    json.dumps(
                        {
                            "type": "result",
                            "subtype": "success",
                            "result": "all green",
                            "session_id": "sess-mcp-1",
                        }
                    )
                ],
            }
        ),
        encoding="utf-8",
    )
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "claude", FAKE_CLI, [str(cli_config)])
    monkeypatch.setenv(
        "PATH",
        f"{bin_dir}{os.pathsep}{Path(sys.executable).parent}{os.pathsep}{os.environ.get('PATH', '')}",
    )

    state = DashboardState()
    app = Starlette(routes=register_dashboard_routes(state))
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=0, log_level="warning"))
    server.install_signal_handlers = lambda: None
    serve_task = asyncio.create_task(server.serve())
    try:
        while not server.started:
            await asyncio.sleep(0.01)
        port = server.servers[0].sockets[0].getsockname()[1]

        root = repository(tmp_path)
        home = tmp_path / "home"
        home.mkdir()
        cfg = replace(
            config(home, targets=(TargetConfig(id="primary", backend="claude"),)),
            host="127.0.0.1",
            port=port,
        )
        runtime = Runtime(cfg)
        state.runtime = runtime
        await runtime.start()
        try:
            project = register_project(runtime, str(root))
            submission = await runtime.submit(project.id, "worker", "run steps")
            job = await runtime.wait(submission.job_id, 15)
            assert job.state == "succeeded"

            wait_payload = json.loads(await tools._job_response(runtime, job, attempts=True))
            assert set(wait_payload) == WAIT_KEYS
            assert set(wait_payload["job"]) == WAIT_JOB_KEYS
            assert "steps" not in wait_payload["job"]
            assert wait_payload["steps"] == expected_steps

            status, detail, _ = await api_request(
                app, f"/dashboard/api/jobs/{job.id}", method="GET"
            )
            assert status == 200
            assert detail["steps"] == expected_steps

            # submit(from_job=...) does not copy steps.
            copied = await runtime.submit_from_job(job.id, project_id=project.id, target="primary")
            copied_view = runtime.database.job(copied.job_id)
            assert copied_view is not None
            copied_wait = json.loads(await tools._job_response(runtime, copied_view, attempts=True))
            assert copied_wait["steps"] is None
            assert set(copied_wait["job"]) == WAIT_JOB_KEYS

            # Terminal job in list.recent has no `steps` key.
            listed = await tools.list_jobs(str(root), _mcp_ctx(runtime))
            list_payload = json.loads(listed)
            recent_row = next(item for item in list_payload["recent"] if item["id"] == job.id)
            assert set(recent_row) == JOB_KEYS
            assert "steps" not in recent_row
        finally:
            await runtime.close()
    finally:
        server.should_exit = True
        await serve_task


def _mcp_ctx(runtime: Any) -> Any:
    async def report_progress(*_args: Any, **_kwargs: Any) -> None:
        return None

    return SimpleNamespace(
        request_id="req-steps",
        request_context=SimpleNamespace(lifespan_context=runtime, request_id="req-steps", params={}),
        report_progress=report_progress,
    )


@pytest.mark.asyncio
async def test_new_attempt_starts_with_null_steps_in_wait_detail_and_list(tmp_path: Path) -> None:
    from refract.api.mcp import tools
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    root = repository(tmp_path)
    home = tmp_path / "home"
    home.mkdir()
    runtime = Runtime(config(home))
    try:
        project = register_project(runtime, str(root))
        db = runtime.database
        db.create_job(
            job_id="job-attempts",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="retry me",
            plan_json="{}",
            session="main",
        )
        db.start_job("job-attempts")
        attempt_1 = db.begin_attempt("job-attempts", "primary", "initial")
        assert attempt_1 is not None
        steps_1 = [
            {"title": "Step 1", "status": "done"},
            {"title": "Step 2", "status": "in_progress"},
        ]
        db.update_attempt_steps(attempt_1, steps_1)

        waited_1 = json.loads(
            await tools.wait(["job-attempts"], _mcp_ctx(runtime), timeout_s=0)
        )
        assert waited_1["steps"] == steps_1
        assert db.job_detail("job-attempts")["steps"] == steps_1

        db.finish_attempt(
            attempt_1, "failed", failure_kind="transient", replay_safe=True, duration_ms=5
        )
        attempt_2 = db.begin_attempt("job-attempts", "primary", "retry")
        assert attempt_2 is not None and attempt_2 != attempt_1

        waited_2 = json.loads(
            await tools.wait(["job-attempts"], _mcp_ctx(runtime), timeout_s=0)
        )
        assert waited_2["steps"] is None
        assert db.job_detail("job-attempts")["steps"] is None

        list_payload = json.loads(await tools.list_jobs(str(root), _mcp_ctx(runtime)))
        active_row = next(item for item in list_payload["active"] if item["id"] == "job-attempts")
        assert active_row["steps"] is None
    finally:
        runtime.database.close()


@pytest.mark.asyncio
async def test_mcp_list_returns_steps_summary_on_active_rows_only(tmp_path: Path) -> None:
    from refract.api.mcp import tools
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository
    from tests.test_mcp_schema_contract import JOB_KEYS

    root = repository(tmp_path)
    home = tmp_path / "home"
    home.mkdir()
    runtime = Runtime(config(home))
    try:
        project = register_project(runtime, str(root))
        db = runtime.database

        # Active job 1: multiple in_progress, done, skipped, failed -> picks first in_progress
        db.create_job(
            job_id="active-with-current",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="work 1",
            plan_json="{}",
            session="s1",
        )
        db.start_job("active-with-current")
        a1 = db.begin_attempt("active-with-current", "primary", "initial")
        assert a1 is not None
        db.update_attempt_steps(
            a1,
            [
                {"title": "Read spec", "status": "done"},
                {"title": "Skip lint", "status": "skipped"},
                {"title": "Write code", "status": "in_progress"},
                {"title": "Run tests", "status": "in_progress"},
                {"title": "Old check", "status": "failed"},
            ],
        )

        # Active job 2: steps with no in_progress -> current is None
        db.create_job(
            job_id="active-no-current",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="work 2",
            plan_json="{}",
            session="s2",
        )
        db.start_job("active-no-current")
        a2 = db.begin_attempt("active-no-current", "primary", "initial")
        assert a2 is not None
        db.update_attempt_steps(
            a2,
            [
                {"title": "First", "status": "done"},
                {"title": "Second", "status": "done"},
                {"title": "Third", "status": "pending"},
            ],
        )

        # Active job 3: queued (no attempt / no steps) -> steps is None
        db.create_job(
            job_id="active-queued",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="work 3",
            plan_json="{}",
            session="s3",
        )

        # Terminal job with steps -> recent row has NO `steps` key
        db.create_job(
            job_id="terminal-with-steps",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="work 4",
            plan_json="{}",
            session="s4",
        )
        db.start_job("terminal-with-steps")
        a4 = db.begin_attempt("terminal-with-steps", "primary", "initial")
        assert a4 is not None
        db.update_attempt_steps(a4, [{"title": "Finished", "status": "done"}])
        db.finish_job("terminal-with-steps", "succeeded", target="primary")

        list_payload = json.loads(await tools.list_jobs(str(root), _mcp_ctx(runtime)))
        active_by_id = {row["id"]: row for row in list_payload["active"]}
        recent_by_id = {row["id"]: row for row in list_payload["recent"]}

        assert set(active_by_id) == {"active-with-current", "active-no-current", "active-queued"}
        for row in active_by_id.values():
            assert set(row) == JOB_KEYS | {"steps"}
        assert active_by_id["active-with-current"]["steps"] == {
            "done": 1,
            "total": 5,
            "current": "Write code",
        }
        assert active_by_id["active-no-current"]["steps"] == {
            "done": 2,
            "total": 3,
            "current": None,
        }
        assert active_by_id["active-queued"]["steps"] is None

        assert set(recent_by_id) == {"terminal-with-steps"}
        assert set(recent_by_id["terminal-with-steps"]) == JOB_KEYS
        assert "steps" not in recent_by_id["terminal-with-steps"]
    finally:
        runtime.database.close()


@pytest.mark.asyncio
async def test_mcp_wait_with_max_steps_and_large_result_stays_within_byte_limit(
    tmp_path: Path,
) -> None:
    from refract.api.mcp import tools
    from refract.api.mcp.responses import MAX_RESPONSE_BYTES, envelope_bytes
    from refract.runtime import Runtime
    from tests.orchestration_helpers import config, register_project, repository

    root = repository(tmp_path)
    home = tmp_path / "home"
    home.mkdir()
    runtime = Runtime(config(home))
    try:
        project = register_project(runtime, str(root))
        db = runtime.database
        db.create_job(
            job_id="job-big",
            project_id=project.id,
            agent="worker",
            profile="balanced",
            prompt="big",
            plan_json="{}",
            session="s1",
        )
        db.start_job("job-big")
        attempt_id = db.begin_attempt("job-big", "primary", "initial")
        assert attempt_id is not None
        max_steps = [{"title": f"S{i:02d}-" + ("x" * 76), "status": "done"} for i in range(12)]
        db.update_attempt_steps(attempt_id, max_steps)
        db.finish_job("job-big", "succeeded", target="primary", text="R" * 50_000)

        raw = await tools.wait(["job-big"], _mcp_ctx(runtime), timeout_s=0)
        assert envelope_bytes(raw) < MAX_RESPONSE_BYTES
        payload = json.loads(raw)
        assert payload["steps"] == max_steps
        assert payload["truncated"] is True
        assert payload["result_path"] is not None
    finally:
        runtime.database.close()
