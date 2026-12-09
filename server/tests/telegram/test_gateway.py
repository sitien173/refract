"""Tests for the read-only Telegram Mini App HTTP gateway."""

from __future__ import annotations

import hashlib
import hmac
import http.client
import http.server
import json
import logging
import os
import re
import threading
from pathlib import Path
from typing import Any, Self
from urllib.parse import unquote, urlencode

import pytest
from starlette.applications import Starlette

from refract import daemon_control
from refract.config.models import TelegramConfig
from refract.telegram import create_gateway_app
from refract.telegram.gateway import DEFAULT_MINIAPP_STATIC_DIR
from refract.tui.client import ApiError, DaemonClient, DaemonUnavailable

TEST_TOKEN = "123456:SECRET-BOT-TOKEN"
ALLOWED_USER_ID = 123456789
BASE_AUTH_DATE = 1_700_000_000
DEFAULT_HOST = "mini.example.com"
DEFAULT_CONFIG = TelegramConfig(
    user_id=ALLOWED_USER_ID,
    public_url=f"https://{DEFAULT_HOST}",
)


def _sign_init_data(
    *,
    user_id: int = ALLOWED_USER_ID,
    auth_date: int = BASE_AUTH_DATE,
    bot_token: str = TEST_TOKEN,
) -> str:
    fields = {
        "query_id": "AAHdF6IQAAAAAN0XohDhrOrc",
        "user": json.dumps(
            {"id": user_id, "first_name": "Operator", "username": "operator"},
            separators=(",", ":"),
        ),
        "auth_date": str(auth_date),
    }
    data_check_string = "\n".join(f"{key}={value}" for key, value in sorted(fields.items()))
    secret_key = hmac.new(b"WebAppData", bot_token.encode("utf-8"), hashlib.sha256).digest()
    signature = hmac.new(
        secret_key,
        data_check_string.encode("utf-8"),
        hashlib.sha256,
    ).hexdigest()
    return urlencode({**fields, "hash": signature})


async def _asgi_request(
    app: Starlette,
    path: str,
    *,
    method: str = "GET",
    headers: tuple[tuple[str, str], ...] | None = None,
    host: str | None = DEFAULT_HOST,
    init_data: str | None = None,
    body: bytes = b"",
) -> tuple[int, bytes, dict[str, str]]:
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
    header_list: list[tuple[str, str]] = list(headers or ())
    if host is not None and not any(key.lower() == "host" for key, _ in header_list):
        header_list.append(("Host", host))
    if init_data is not None and not any(
        key.lower() == "x-telegram-init-data" for key, _ in header_list
    ):
        header_list.append(("X-Telegram-Init-Data", init_data))

    scope = {
        "type": "http",
        "http_version": "1.1",
        "method": method,
        "path": path_only,
        "raw_path": raw_path.encode("latin1"),
        "query_string": query.encode("latin1"),
        "headers": [
            (key.lower().encode("latin1"), val.encode("latin1"))
            for key, val in header_list
        ],
        "client": ("127.0.0.1", 50000),
        "server": ("127.0.0.1", 8766),
        "scheme": "http",
        "root_path": "",
        "app": None,
    }
    await app(scope, receive, send)
    start = next(message for message in sent if message["type"] == "http.response.start")
    chunks = [
        message.get("body", b"")
        for message in sent
        if message["type"] == "http.response.body"
    ]
    response_headers = {
        key.decode("latin1").lower(): val.decode("latin1")
        for key, val in start.get("headers", [])
    }
    return start["status"], b"".join(chunks), response_headers


def _assert_no_cors_or_frame_headers(headers: dict[str, str]) -> None:
    assert "x-frame-options" not in headers
    assert not any(key.startswith("access-control-") for key in headers)


def _assert_error_envelope(
    raw_body: bytes,
    headers: dict[str, str],
    *,
    expected_code: str,
) -> dict[str, Any]:
    assert headers.get("cache-control") == "no-store"
    assert headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(headers)
    payload = json.loads(raw_body.decode("utf-8"))
    assert set(payload.keys()) == {"error", "code", "unchanged", "recovery"}
    assert payload["code"] == expected_code
    assert isinstance(payload["error"], str) and payload["error"]
    return payload


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "bad_host",
    [
        None,
        "",
        "evil.example.com",
        "mini.example.com:8443",
        "mini.example.com:80",
        "mini.example.com..",
        "mini.example.com:",
        "user@mini.example.com",
        "mini.example.com/path",
        "mini.example.com evil",
    ],
    ids=[
        "missing",
        "empty",
        "different-host",
        "wrong-port-8443",
        "wrong-port-80",
        "two-trailing-dots",
        "empty-port",
        "userinfo",
        "path-in-host",
        "whitespace",
    ],
)
async def test_wrong_host_returns_403_on_api_and_miniapp_paths(bad_host: str | None) -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))
    signed = _sign_init_data()

    for path in ("/dashboard/api/overview", "/miniapp/", "/unknown"):
        status, body, headers = await _asgi_request(
            app,
            path,
            host=bad_host,
            init_data=signed,
        )
        assert status == 403
        _assert_error_envelope(body, headers, expected_code="forbidden")


@pytest.mark.asyncio
async def test_duplicate_host_headers_return_403() -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        host=None,
        headers=(("Host", DEFAULT_HOST), ("Host", DEFAULT_HOST)),
        init_data=_sign_init_data(),
    )

    assert status == 403
    _assert_error_envelope(body, headers, expected_code="forbidden")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "valid_host",
    [
        "mini.example.com",
        "MINI.EXAMPLE.COM",
        "mini.example.com.",
        "mini.example.com:443",
        "MINI.EXAMPLE.COM.:443",
    ],
    ids=["exact", "uppercase", "trailing-dot", "explicit-443", "upper-dot-443"],
)
async def test_host_comparison_normalizes_case_single_dot_and_default_port(
    valid_host: str,
) -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))

    status, body, headers = await _asgi_request(
        app,
        "/unknown-path",
        host=valid_host,
    )

    assert status == 404
    _assert_error_envelope(body, headers, expected_code="not_found")


@pytest.mark.asyncio
async def test_custom_port_in_public_url_must_match_host_port() -> None:
    config = TelegramConfig(user_id=ALLOWED_USER_ID, public_url="https://mini.example.com:8443")
    app = create_gateway_app(config, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))

    bad_status, bad_body, bad_headers = await _asgi_request(
        app, "/unknown", host="mini.example.com"
    )
    assert bad_status == 403
    _assert_error_envelope(bad_body, bad_headers, expected_code="forbidden")

    ok_status, ok_body, ok_headers = await _asgi_request(
        app, "/unknown", host="MINI.EXAMPLE.COM.:8443"
    )
    assert ok_status == 404
    _assert_error_envelope(ok_body, ok_headers, expected_code="not_found")


@pytest.mark.asyncio
async def test_api_auth_rejects_missing_invalid_and_expired_init_data(
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level(logging.DEBUG)
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 3601))
    expired = _sign_init_data(auth_date=BASE_AUTH_DATE)
    wrong_sig = _sign_init_data(auth_date=BASE_AUTH_DATE + 3600, bot_token="999999:OTHER")

    for bad_header in (None, "", "garbage", wrong_sig, expired):
        status, body, headers = await _asgi_request(
            app,
            "/dashboard/api/overview",
            init_data=bad_header,
        )
        assert status == 401
        _assert_error_envelope(body, headers, expected_code="unauthorized")
        text = body.decode("utf-8")
        assert TEST_TOKEN not in text
        if bad_header:
            assert bad_header not in text

    for record in caplog.records:
        msg = record.getMessage()
        assert TEST_TOKEN not in msg
        assert expired not in msg
        assert wrong_sig not in msg


@pytest.mark.asyncio
async def test_api_auth_rejects_duplicate_init_data_header() -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))
    signed = _sign_init_data()

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        headers=(
            ("X-Telegram-Init-Data", signed),
            ("X-Telegram-Init-Data", signed),
        ),
    )

    assert status == 401
    _assert_error_envelope(body, headers, expected_code="unauthorized")


@pytest.mark.asyncio
async def test_api_auth_rejects_wrong_user_id_with_403() -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))
    other_user = _sign_init_data(user_id=999999999)

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        init_data=other_user,
    )

    assert status == 403
    _assert_error_envelope(body, headers, expected_code="forbidden")
    assert TEST_TOKEN not in body.decode("utf-8")
    assert other_user not in body.decode("utf-8")


@pytest.mark.asyncio
async def test_rate_limit_allows_120_in_60s_rejects_121st_and_recovers_after_window() -> None:
    current = [100.0]
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        clock=lambda: current[0],
        now=lambda: float(BASE_AUTH_DATE + 10),
    )
    signed = _sign_init_data()

    # Wrong host happens before rate limiting and must not consume quota.
    wrong_status, _, _ = await _asgi_request(
        app, "/dashboard/api/unknown", host="evil.example.com", init_data=signed
    )
    assert wrong_status == 403

    # Non-API paths do not consume API quota.
    non_api_status, _, _ = await _asgi_request(app, "/unknown")
    assert non_api_status == 404

    for idx in range(120):
        current[0] = 100.0 + idx * 0.25
        status, body, headers = await _asgi_request(
            app,
            "/dashboard/api/unknown",
            init_data=signed,
        )
        assert status == 404
        _assert_error_envelope(body, headers, expected_code="not_found")

    # 121st request at t=130.0 (within 60s of t=100.0) returns 429 even without auth.
    current[0] = 130.0
    status, body, headers = await _asgi_request(app, "/dashboard/api/overview")
    assert status == 429
    _assert_error_envelope(body, headers, expected_code="rate_limited")
    assert "retry-after" in headers
    assert int(headers["retry-after"]) == 30

    # Still blocked at t=159.9.
    current[0] = 159.9
    status, body, headers = await _asgi_request(app, "/dashboard/api/overview", init_data=signed)
    assert status == 429
    assert int(headers["retry-after"]) == 1

    # Once t=160.0 is reached, the t=100.0 slot expires and the request passes rule 2.
    current[0] = 160.0
    status, body, headers = await _asgi_request(app, "/dashboard/api/unknown", init_data=signed)
    assert status == 404
    _assert_error_envelope(body, headers, expected_code="not_found")


@pytest.mark.asyncio
@pytest.mark.parametrize("method", ["HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"])
async def test_non_get_methods_return_405(method: str) -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))
    signed = _sign_init_data()

    api_status, api_body, api_headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        method=method,
        init_data=signed,
    )
    assert api_status == 405
    assert api_headers.get("allow") == "GET"
    _assert_error_envelope(api_body, api_headers, expected_code="method_not_allowed")

    static_status, static_body, static_headers = await _asgi_request(
        app,
        "/miniapp/",
        method=method,
    )
    assert static_status == 405
    assert static_headers.get("allow") == "GET"
    _assert_error_envelope(static_body, static_headers, expected_code="method_not_allowed")


class _FakeDaemonClient:
    def __init__(self) -> None:
        self.calls: list[tuple[str, dict[str, Any]]] = []
        self.thread_ids: list[int] = []
        self.responses: dict[str, Any] = {
            "overview": {
                "now": "2026-12-09T12:00:00+00:00",
                "counts": {"running": 1, "queued": 2, "extra_count": 99},
                "active": [
                    {
                        "id": "job-1",
                        "state": "running",
                        "agent": "worker-implement",
                        "profile": "balanced",
                        "target": "codex-main",
                        "project_root": "/repo/app",
                        "created_at": "2026-12-09T11:50:00+00:00",
                        "started_at": "2026-12-09T11:51:00+00:00",
                        "attempt_seq": 1,
                        "attempt_started_at": "2026-12-09T11:51:00+00:00",
                        "timeout_s": 600,
                        "deadline_at": "2026-12-09T12:01:00+00:00",
                        "steps": {
                            "done": 1,
                            "total": 3,
                            "current": "Run tests",
                            "extra_step_summary": "drop-me",
                        },
                        "pending_question": {
                            "question_id": "q-1",
                            "text": "Continue?",
                            "secret_token": "drop-me",
                        },
                        "plan_json": '{"secret": true}',
                    },
                ],
                "recent_failures": {
                    "since": "2026-12-08T12:00:00+00:00",
                    "count": 1,
                    "jobs": [
                        {
                            "id": "job-fail",
                            "agent": "code-review",
                            "target": "claude-main",
                            "failure_kind": "timeout",
                            "finished_at": "2026-12-09T10:00:00+00:00",
                            "internal_trace": "drop-me",
                        },
                    ],
                    "extra_recent": "drop-me",
                },
                "extra_top": "drop-me",
            },
            "live": {
                "generated_at": "2026-12-09T12:00:00+00:00",
                "counts": {"queued": 1, "running": 1, "extra_count": 5},
                "jobs": [
                    {
                        "id": "job-live",
                        "state": "running",
                        "agent": "worker-implement",
                        "profile": "balanced",
                        "target": "codex-main",
                        "model": "gpt-5",
                        "project_root": "/repo/app",
                        "started_at": "2026-12-09T11:55:00+00:00",
                        "updated_at": "2026-12-09T11:59:00+00:00",
                        "steps": [
                            {
                                "title": "Inspect",
                                "status": "in_progress",
                                "extra_step": "drop-me",
                            },
                        ],
                        "events_committed": 4,
                        "pending_question": True,
                        "latest": [
                            {
                                "seq": 4,
                                "ts": 1700000100,
                                "kind": "text",
                                "text": "Running tests",
                                "raw_data": "drop-me",
                            },
                        ],
                        "pgid": 4321,
                    },
                ],
                "extra_top": "drop-me",
            },
            "jobs": {
                "jobs": [
                    {
                        "id": "job-1",
                        "state": "succeeded",
                        "project_id": "p1",
                        "project_root": "/repo/app",
                        "repo_root": "/repo/app",
                        "branch": "main",
                        "removed": False,
                        "agent": "worker-implement",
                        "profile": "balanced",
                        "target": "codex-main",
                        "session": "sess-1",
                        "from_job": "",
                        "failure_kind": None,
                        "created_at": "2026-12-09T11:00:00+00:00",
                        "updated_at": "2026-12-09T11:10:00+00:00",
                        "secret_env": "drop-me",
                    },
                ],
                "next_cursor": "cursor-2",
                "options": {
                    "states": ["succeeded"],
                    "projects": [{"id": "p1", "root": "/repo/app", "extra_proj": "drop-me"}],
                    "repos": [
                        {
                            "root": "/repo/app",
                            "worktrees": [
                                {
                                    "project_id": "p1",
                                    "root": "/repo/app",
                                    "branch": "main",
                                    "removed": False,
                                    "extra_wt": "drop-me",
                                },
                            ],
                            "extra_repo": "drop-me",
                        },
                    ],
                    "agents": ["worker-implement"],
                    "targets": ["codex-main"],
                    "extra_options": "drop-me",
                },
                "extra_top": "drop-me",
            },
            "job": {
                "id": "job-1",
                "state": "failed",
                "project_id": "p1",
                "project_root": "/repo/app",
                "agent": "worker-implement",
                "profile": "balanced",
                "target": "codex-main",
                "session": "sess-1",
                "from_job": "",
                "failure_kind": "transient",
                "created_at": "2026-12-09T11:00:00+00:00",
                "updated_at": "2026-12-09T11:10:00+00:00",
                "started_at": "2026-12-09T11:01:00+00:00",
                "finished_at": "2026-12-09T11:10:00+00:00",
                "prompt": "Fix the bug",
                "result": {
                    "text": "Output text",
                    "error": "Timeout",
                    "failure_kind": "transient",
                    "model": "gpt-5",
                    "duration_ms": 5400,
                    "tokens": {
                        "input": 100,
                        "output": 50,
                        "custom_metric": 12,
                        "cache_write": None,
                    },
                    "next_target": "drop-me",
                },
                "pending_question": {
                    "question_id": "q-9",
                    "text": "Proceed?",
                    "extra_q": "drop-me",
                },
                "steps": [{"title": "Build", "status": "done", "extra_step": "drop-me"}],
                "attempts": [
                    {
                        "seq": 1,
                        "reason": "initial",
                        "target": "codex-main",
                        "backend": "codex",
                        "model": "gpt-5",
                        "reasoning": "high",
                        "state": "failed",
                        "failure_kind": "transient",
                        "started_at": "2026-12-09T11:01:00+00:00",
                        "finished_at": "2026-12-09T11:10:00+00:00",
                        "duration_ms": 5400,
                        "replay_safe": True,
                        "tokens": {
                            "context_used": 1000,
                            "context_window": 200000,
                            "input": 100,
                            "output": 50,
                            "cache_read": 20,
                            "cache_write": 0,
                            "extra_token_field": 999,
                        },
                        "extra_attempt": "drop-me",
                    },
                ],
                "timeout_s": 300,
                "target_count": 2,
                "reasoning": "high",
                "plan_json": '{"secret": 1}',
                "extra_top": "drop-me",
            },
            "stats": {
                "days": 7,
                "work_delegated": {
                    "by_agent": {"worker-implement": {"succeeded": 3, "failed": 1}},
                    "by_state": {"succeeded": 3, "failed": 1},
                    "breakdown": [
                        {
                            "profile": "balanced",
                            "agent": "worker-implement",
                            "target": "codex-main",
                            "state": "succeeded",
                            "jobs": 3,
                            "extra_row": "drop-me",
                        },
                    ],
                    "worker_hours": 1.25,
                    "success_rate": 0.75,
                    "daily": {
                        "2026-12-09": {
                            "succeeded": 3,
                            "failed": 1,
                            "extra_day": 99,
                        },
                    },
                    "extra_work": "drop-me",
                },
                "failover_saves": {
                    "skipped_targets": 1,
                    "retries": 2,
                    "attempts_by_reason": {"initial": 4, "retry": 2},
                    "unknown_skipped_targets": 0,
                    "unknown_attempts": 0,
                    "extra_failover": "drop-me",
                },
                "tokens": {
                    "total": {
                        "input": 1000,
                        "uncached_input": 800,
                        "output": 400,
                        "cache_read": 200,
                        "cache_write": 50,
                        "jobs": 4,
                        "cache_hit_ratio": 0.2,
                        "extra_total": "drop-me",
                    },
                    "by_backend": {
                        "codex": {
                            "input": 1000,
                            "uncached_input": 800,
                            "output": 400,
                            "cache_read": 200,
                            "cache_write": 50,
                            "jobs": 4,
                            "cache_hit_ratio": 0.2,
                            "extra_backend": "drop-me",
                        },
                    },
                    "by_model": {
                        "gpt-5": {
                            "input": 1000,
                            "uncached_input": 800,
                            "output": 400,
                            "cache_read": 200,
                            "cache_write": 50,
                            "jobs": 4,
                            "cache_hit_ratio": 0.2,
                            "extra_model": "drop-me",
                        },
                    },
                    "by_target": {
                        "codex-main": {
                            "input": 1000,
                            "uncached_input": 800,
                            "output": 400,
                            "cache_read": 200,
                            "cache_write": 50,
                            "jobs": 4,
                            "cache_hit_ratio": 0.2,
                            "extra_target": "drop-me",
                        },
                    },
                    "extra_tokens": "drop-me",
                },
                "extra_top": "drop-me",
            },
            "quotas": {
                "probing": True,
                "providers": [
                    {
                        "id": "claude",
                        "label": "Claude",
                        "status": "ok",
                        "stale": False,
                        "fetched_at": "2026-12-09T12:00:00+00:00",
                        "hint": None,
                        "windows": [
                            {
                                "id": "five_hour",
                                "label": "5h",
                                "used_percent": 32.5,
                                "window_minutes": 300,
                                "resets_at": "2026-12-09T15:00:00+00:00",
                                "extra_window": "drop-me",
                            },
                        ],
                        "extra_provider": "drop-me",
                    },
                ],
                "extra_top": "drop-me",
            },
            "targets": {
                "targets": [
                    {
                        "id": "codex-main",
                        "model": "gpt-5",
                        "backend": "codex",
                        "max_concurrency": 2,
                        "active": 1,
                        "healthy": True,
                        "circuit_open_until": "",
                        "breaker_state": "closed",
                        "cooldown_s": 0,
                        "probing": False,
                        "env": {"API_KEY": "must-not-leak"},
                        "args": ["--secret"],
                    },
                ],
                "config": {
                    "attempted_at": "2026-12-09T11:00:00+00:00",
                    "successful_at": "2026-12-09T11:00:00+00:00",
                    "source_path": "/home/op/.refract/config.toml",
                    "modification_time": "2026-12-09T10:59:00+00:00",
                    "revision": "rev-1",
                    "valid": True,
                    "latest_error": "",
                    "last_known_good_revision": "rev-1",
                    "extra_config": "drop-me",
                },
                "extra_top": "drop-me",
            },
        }
        self.error: Exception | None = None

    def _record(self, name: str, **kwargs: Any) -> dict[str, Any]:
        self.thread_ids.append(threading.get_ident())
        self.calls.append((name, kwargs))
        if self.error is not None:
            raise self.error
        return self.responses[name]

    def overview(self) -> dict[str, Any]:
        return self._record("overview")

    def live(self) -> dict[str, Any]:
        return self._record("live")

    def jobs(self, **filters: str | int | None) -> dict[str, Any]:
        return self._record("jobs", **filters)

    def job(self, job_id: str) -> dict[str, Any]:
        return self._record("job", job_id=job_id)

    def stats(self, days: int = 7, tz_offset_minutes: int | None = None) -> dict[str, Any]:
        return self._record("stats", days=days, tz_offset_minutes=tz_offset_minutes)

    def quotas(self) -> dict[str, Any]:
        return self._record("quotas")

    def targets(self) -> dict[str, Any]:
        return self._record("targets")


def _assert_ok_api_headers(headers: dict[str, str]) -> None:
    assert headers.get("cache-control") == "no-store"
    assert headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(headers)


@pytest.mark.asyncio
async def test_overview_endpoint_returns_only_schema_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/overview?ignored=1", init_data=_sign_init_data()
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("overview", {})]
    assert set(payload.keys()) == {"now", "counts", "active", "recent_failures"}
    assert payload["counts"] == {"running": 1, "queued": 2}
    assert set(payload["active"][0].keys()) == {
        "id",
        "state",
        "agent",
        "profile",
        "target",
        "project_root",
        "created_at",
        "started_at",
        "attempt_seq",
        "attempt_started_at",
        "timeout_s",
        "deadline_at",
        "steps",
        "pending_question",
    }
    assert payload["active"][0]["steps"] == {"done": 1, "total": 3, "current": "Run tests"}
    assert payload["active"][0]["pending_question"] == {"question_id": "q-1", "text": "Continue?"}
    assert set(payload["recent_failures"].keys()) == {"since", "count", "jobs"}
    assert set(payload["recent_failures"]["jobs"][0].keys()) == {
        "id",
        "agent",
        "target",
        "failure_kind",
        "finished_at",
    }


@pytest.mark.asyncio
async def test_live_endpoint_returns_only_schema_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/live?limit=999", init_data=_sign_init_data()
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("live", {})]
    assert set(payload.keys()) == {"generated_at", "counts", "jobs"}
    assert payload["counts"] == {"queued": 1, "running": 1}
    row = payload["jobs"][0]
    assert set(row.keys()) == {
        "id",
        "state",
        "agent",
        "profile",
        "target",
        "model",
        "project_root",
        "started_at",
        "updated_at",
        "steps",
        "events_committed",
        "pending_question",
        "latest",
    }
    assert row["steps"] == [{"title": "Inspect", "status": "in_progress"}]
    assert row["latest"] == [{"seq": 4, "ts": 1700000100, "kind": "text", "text": "Running tests"}]


@pytest.mark.asyncio
async def test_jobs_endpoint_filters_params_and_drops_unknown_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/jobs?state=failed&cursor=c1&limit=25"
        "&q=secret&agent=a&project=p1&repo=/r&target=t&extra=1",
        init_data=_sign_init_data(),
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("jobs", {"state": "failed", "cursor": "c1", "limit": 25})]
    assert set(payload.keys()) == {"jobs", "next_cursor", "options"}
    assert "secret_env" not in payload["jobs"][0]
    assert set(payload["options"].keys()) == {"states", "projects", "repos", "agents", "targets"}
    assert payload["options"]["projects"] == [{"id": "p1", "root": "/repo/app"}]
    assert payload["options"]["repos"] == [
        {
            "root": "/repo/app",
            "worktrees": [
                {
                    "project_id": "p1",
                    "root": "/repo/app",
                    "branch": "main",
                    "removed": False,
                },
            ],
        },
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "query",
    ["limit=abc", "limit=0", "limit=-1", "limit=201"],
    ids=["non-int", "zero", "negative", "too-large"],
)
async def test_jobs_endpoint_rejects_invalid_limit(query: str) -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, f"/dashboard/api/jobs?{query}", init_data=_sign_init_data()
    )

    assert status == 400
    _assert_error_envelope(body, headers, expected_code="invalid_request")
    assert fake.calls == []


@pytest.mark.asyncio
async def test_job_detail_endpoint_returns_only_schema_fields_and_preserves_tokens_map() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/jobs/job-1?extra=1", init_data=_sign_init_data()
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("job", {"job_id": "job-1"})]
    assert "extra_top" not in payload
    assert "plan_json" not in payload
    assert "repo_root" not in payload
    assert payload["prompt"] == "Fix the bug"
    assert set(payload["result"].keys()) == {
        "text",
        "error",
        "failure_kind",
        "model",
        "duration_ms",
        "tokens",
    }
    assert payload["result"]["tokens"] == {
        "input": 100,
        "output": 50,
        "custom_metric": 12,
        "cache_write": None,
    }
    assert payload["pending_question"] == {"question_id": "q-9", "text": "Proceed?"}
    assert payload["steps"] == [{"title": "Build", "status": "done"}]
    attempt = payload["attempts"][0]
    assert "reasoning" not in attempt
    assert "extra_attempt" not in attempt
    assert set(attempt["tokens"].keys()) == {
        "context_used",
        "context_window",
        "input",
        "output",
        "cache_read",
        "cache_write",
    }


@pytest.mark.asyncio
async def test_stats_endpoint_filters_params_preserves_maps_and_drops_unknown_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/stats?days=30&tz_offset_minutes=420&extra=drop",
        init_data=_sign_init_data(),
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("stats", {"days": 30, "tz_offset_minutes": 420})]
    assert set(payload.keys()) == {"days", "work_delegated", "failover_saves", "tokens"}
    assert set(payload["work_delegated"].keys()) == {
        "by_agent",
        "by_state",
        "breakdown",
        "worker_hours",
        "success_rate",
        "daily",
    }
    assert payload["work_delegated"]["by_agent"] == {
        "worker-implement": {"succeeded": 3, "failed": 1}
    }
    assert payload["work_delegated"]["daily"] == {"2026-12-09": {"succeeded": 3, "failed": 1}}
    assert "extra_row" not in payload["work_delegated"]["breakdown"][0]
    assert set(payload["failover_saves"].keys()) == {
        "skipped_targets",
        "retries",
        "attempts_by_reason",
        "unknown_skipped_targets",
        "unknown_attempts",
    }
    assert set(payload["tokens"].keys()) == {"total", "by_backend", "by_model", "by_target"}
    for bucket in (
        payload["tokens"]["total"],
        payload["tokens"]["by_backend"]["codex"],
        payload["tokens"]["by_model"]["gpt-5"],
        payload["tokens"]["by_target"]["codex-main"],
    ):
        assert set(bucket.keys()) == {
            "input",
            "uncached_input",
            "output",
            "cache_read",
            "cache_write",
            "jobs",
            "cache_hit_ratio",
        }


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "query",
    ["days=2", "days=abc", "tz_offset_minutes=abc", "tz_offset_minutes=1441"],
    ids=["bad-days", "non-int-days", "non-int-tz", "out-of-range-tz"],
)
async def test_stats_endpoint_rejects_invalid_params(query: str) -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, f"/dashboard/api/stats?{query}", init_data=_sign_init_data()
    )

    assert status == 400
    _assert_error_envelope(body, headers, expected_code="invalid_request")
    assert fake.calls == []


@pytest.mark.asyncio
async def test_quotas_endpoint_never_forwards_refresh_and_drops_unknown_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/quotas?refresh=1&other=2", init_data=_sign_init_data()
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("quotas", {})]
    assert set(payload.keys()) == {"probing", "providers"}
    provider = payload["providers"][0]
    assert set(provider.keys()) == {
        "id",
        "label",
        "status",
        "stale",
        "fetched_at",
        "hint",
        "windows",
    }
    assert set(provider["windows"][0].keys()) == {
        "id",
        "label",
        "used_percent",
        "window_minutes",
        "resets_at",
    }


@pytest.mark.asyncio
async def test_targets_endpoint_returns_only_schema_fields() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/targets?extra=1", init_data=_sign_init_data()
    )

    assert status == 200
    _assert_ok_api_headers(headers)
    payload = json.loads(body.decode("utf-8"))
    assert fake.calls == [("targets", {})]
    assert set(payload.keys()) == {"targets", "config"}
    assert set(payload["targets"][0].keys()) == {
        "id",
        "model",
        "backend",
        "max_concurrency",
        "active",
        "healthy",
        "circuit_open_until",
        "breaker_state",
        "cooldown_s",
        "probing",
    }
    assert set(payload["config"].keys()) == {
        "attempted_at",
        "successful_at",
        "source_path",
        "modification_time",
        "revision",
        "valid",
        "latest_error",
        "last_known_good_revision",
    }


@pytest.mark.asyncio
async def test_daemon_unavailable_returns_503_with_safe_message() -> None:
    fake = _FakeDaemonClient()
    fake.error = DaemonUnavailable("internal socket path /var/run/secret")
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/overview", init_data=_sign_init_data()
    )

    assert status == 503
    payload = _assert_error_envelope(body, headers, expected_code="daemon_unavailable")
    assert "secret" not in payload["error"]
    assert "unavailable" in payload["error"].lower()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("api_status", "api_code", "expected_status"),
    [
        (404, "unknown_job", 404),
        (400, "invalid_request", 400),
        (503, "runtime_unavailable", 503),
        (200, "invalid_response", 502),
    ],
    ids=["not-found", "bad-request", "runtime-unavailable", "non-error-status-mapped-502"],
)
async def test_daemon_api_error_passes_status_and_code_with_fixed_safe_message(
    api_status: int,
    api_code: str,
    expected_status: int,
) -> None:
    fake = _FakeDaemonClient()
    fake.error = ApiError(api_status, api_code, "raw internal traceback /secret/path")
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/jobs/missing", init_data=_sign_init_data()
    )

    assert status == expected_status
    payload = _assert_error_envelope(body, headers, expected_code=api_code)
    assert "traceback" not in payload["error"]
    assert "/secret/path" not in payload["error"]


@pytest.mark.asyncio
async def test_malformed_daemon_payload_returns_502() -> None:
    fake = _FakeDaemonClient()
    fake.responses["targets"] = {"targets": "not-a-list"}
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app, "/dashboard/api/targets", init_data=_sign_init_data()
    )

    assert status == 502
    _assert_error_envelope(body, headers, expected_code="invalid_response")


@pytest.mark.asyncio
async def test_sync_daemon_client_runs_off_the_event_loop_thread() -> None:
    fake = _FakeDaemonClient()
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )
    loop_thread = threading.get_ident()

    status, _, _ = await _asgi_request(
        app, "/dashboard/api/overview", init_data=_sign_init_data()
    )

    assert status == 200
    assert len(fake.thread_ids) == 1
    assert fake.thread_ids[0] != loop_thread


@pytest.mark.asyncio
async def test_default_daemon_client_does_not_forward_browser_headers_or_refresh(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    recorded: list[tuple[str, dict[str, str]]] = []
    quota_payload = json.dumps({"probing": False, "providers": [], "extra": "drop"}).encode("utf-8")

    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            recorded.append((self.path, {k.lower(): v for k, v in self.headers.items()}))
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(quota_payload)))
            self.end_headers()
            self.wfile.write(quota_payload)

        def log_message(self, format: str, *args: Any) -> None:
            return None

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    (tmp_path / "daemon.json").write_text(
        json.dumps({"token": "DAEMON-SECRET-TOKEN", "host": "127.0.0.1", "port": port, "pid": 1}),
        encoding="utf-8",
    )

    try:
        app = create_gateway_app(
            DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10)
        )
        status, body, headers = await _asgi_request(
            app,
            "/dashboard/api/quotas?refresh=1",
            headers=(
                ("Host", DEFAULT_HOST),
                ("Origin", "https://mini.example.com"),
                ("Sec-Fetch-Site", "same-origin"),
                ("Cookie", "session=secret-cookie"),
                ("X-Telegram-Init-Data", _sign_init_data()),
            ),
        )
    finally:
        server.shutdown()
        server.server_close()
        thread.join(5)

    assert status == 200
    _assert_ok_api_headers(headers)
    assert json.loads(body.decode("utf-8")) == {"probing": False, "providers": []}
    assert len(recorded) == 1
    daemon_path, daemon_headers = recorded[0]
    assert daemon_path == "/dashboard/api/quotas"
    assert "origin" not in daemon_headers
    assert "sec-fetch-site" not in daemon_headers
    assert "cookie" not in daemon_headers
    assert "x-telegram-init-data" not in daemon_headers
    assert "authorization" not in daemon_headers
    assert daemon_headers.get("host") == f"127.0.0.1:{port}"
    assert "DAEMON-SECRET-TOKEN" not in json.dumps(daemon_headers)


def _make_static_dir(tmp_path: Path) -> Path:
    static_dir = tmp_path / "miniapp"
    assets_dir = static_dir / "assets"
    assets_dir.mkdir(parents=True)
    (static_dir / "index.html").write_text(
        "<!doctype html><html><body>miniapp-shell</body></html>",
        encoding="utf-8",
    )
    (assets_dir / "app.js").write_text("console.log('miniapp');\n", encoding="utf-8")
    nested = assets_dir / "chunks"
    nested.mkdir()
    (nested / "chunk.css").write_text("body { margin: 0; }\n", encoding="utf-8")
    (tmp_path / "secret.txt").write_text("top-secret", encoding="utf-8")
    return static_dir


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "path",
    ["/miniapp", "/miniapp/", "/miniapp/jobs/abc", "/miniapp/usage", "/miniapp/targets"],
    ids=["root-no-slash", "root-slash", "deep-link-job", "usage-tab", "targets-tab"],
)
async def test_miniapp_shell_routes_return_index_html_with_no_cache(
    tmp_path: Path,
    path: str,
) -> None:
    static_dir = _make_static_dir(tmp_path)
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    status, body, headers = await _asgi_request(app, path)

    assert status == 200
    assert b"miniapp-shell" in body
    assert headers.get("content-type", "").startswith("text/html")
    assert headers.get("cache-control") == "no-cache"
    assert headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(headers)


@pytest.mark.asyncio
async def test_miniapp_assets_serves_existing_files_and_404_for_missing(tmp_path: Path) -> None:
    static_dir = _make_static_dir(tmp_path)
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    js_status, js_body, js_headers = await _asgi_request(app, "/miniapp/assets/app.js")
    assert js_status == 200
    assert js_body == b"console.log('miniapp');\n"
    assert js_headers.get("cache-control") == "no-store"
    assert js_headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(js_headers)

    css_status, css_body, css_headers = await _asgi_request(
        app, "/miniapp/assets/chunks/chunk.css"
    )
    assert css_status == 200
    assert css_body == b"body { margin: 0; }\n"
    assert css_headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(css_headers)

    missing_status, missing_body, missing_headers = await _asgi_request(
        app, "/miniapp/assets/missing.js"
    )
    assert missing_status == 404
    _assert_error_envelope(missing_body, missing_headers, expected_code="not_found")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "traversal_path",
    [
        "/miniapp/assets/../index.html",
        "/miniapp/assets/../../secret.txt",
        "/miniapp/assets/%2e%2e/index.html",
        "/miniapp/assets/..%2f..%2fsecret.txt",
        "/miniapp/assets/..%5csecret.txt",
        "/miniapp/../secret.txt",
        "/miniapp/%2e%2e/secret.txt",
        "/miniapp/jobs/../../secret.txt",
    ],
    ids=[
        "asset-parent-index",
        "asset-parent-secret",
        "asset-encoded-dotdot",
        "asset-encoded-slash",
        "asset-encoded-backslash",
        "shell-parent-secret",
        "shell-encoded-dotdot",
        "shell-nested-dotdot",
    ],
)
async def test_miniapp_path_traversal_returns_404(
    tmp_path: Path,
    traversal_path: str,
) -> None:
    static_dir = _make_static_dir(tmp_path)
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    status, body, headers = await _asgi_request(app, traversal_path)

    assert status == 404
    assert b"top-secret" not in body
    assert b"miniapp-shell" not in body
    _assert_error_envelope(body, headers, expected_code="not_found")


@pytest.mark.asyncio
async def test_miniapp_asset_symlink_escaping_static_root_returns_404(tmp_path: Path) -> None:
    static_dir = _make_static_dir(tmp_path)
    escape_link = static_dir / "assets" / "escape.txt"
    try:
        os.symlink(tmp_path / "secret.txt", escape_link)
    except (OSError, NotImplementedError):
        pytest.skip("symlinks unavailable on this platform")

    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    status, body, headers = await _asgi_request(app, "/miniapp/assets/escape.txt")

    assert status == 404
    assert b"top-secret" not in body
    _assert_error_envelope(body, headers, expected_code="not_found")


@pytest.mark.asyncio
async def test_missing_static_folder_returns_404_for_miniapp_paths(tmp_path: Path) -> None:
    missing_dir = tmp_path / "does-not-exist"
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=missing_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    for path in ("/miniapp", "/miniapp/", "/miniapp/jobs/abc", "/miniapp/assets/app.js"):
        status, body, headers = await _asgi_request(app, path)
        assert status == 404
        _assert_error_envelope(body, headers, expected_code="not_found")


@pytest.mark.asyncio
async def test_wrong_host_rejected_with_403_even_when_miniapp_files_exist(tmp_path: Path) -> None:
    static_dir = _make_static_dir(tmp_path)
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    for path in ("/miniapp/", "/miniapp/jobs/abc", "/miniapp/assets/app.js"):
        status, body, headers = await _asgi_request(app, path, host="evil.example.com")
        assert status == 403
        assert b"miniapp-shell" not in body
        assert b"console.log" not in body
        _assert_error_envelope(body, headers, expected_code="forbidden")


@pytest.mark.asyncio
async def test_stats_defaults_unknown_quota_status_unexposed_routes_and_head() -> None:
    fake = _FakeDaemonClient()
    fake.responses["quotas"]["providers"][0]["status"] = "future_unknown_status"
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, client=fake, now=lambda: float(BASE_AUTH_DATE + 10)
    )
    signed = _sign_init_data()

    stats_status, _, _ = await _asgi_request(app, "/dashboard/api/stats", init_data=signed)
    assert stats_status == 200
    assert fake.calls[-1] == ("stats", {"days": 7, "tz_offset_minutes": 0})

    quotas_status, quotas_body, _ = await _asgi_request(
        app, "/dashboard/api/quotas", init_data=signed
    )
    assert quotas_status == 200
    assert json.loads(quotas_body.decode("utf-8"))["providers"][0]["status"] == "error"

    output_status, output_body, output_headers = await _asgi_request(
        app, "/dashboard/api/jobs/job-1/output", init_data=signed
    )
    assert output_status == 404
    _assert_error_envelope(output_body, output_headers, expected_code="not_found")

    head_status, head_body, head_headers = await _asgi_request(
        app, "/dashboard/api/overview", method="HEAD", init_data=signed
    )
    assert head_status == 405
    assert head_headers.get("allow") == "GET"
    _assert_error_envelope(head_body, head_headers, expected_code="method_not_allowed")

    assert DEFAULT_MINIAPP_STATIC_DIR.name == "miniapp"
    assert DEFAULT_MINIAPP_STATIC_DIR.parent.name == "dashboard_static"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "oversized_host",
    [
        f"mini.example.com:{'9' * 5000}",
        f"[::1]:{'9' * 5000}",
        "mini.example.com:000443",
    ],
    ids=["hostname-5000-digit-port", "ipv6-5000-digit-port", "six-digit-padded-port"],
)
async def test_host_with_oversized_digit_port_returns_403_not_500(
    oversized_host: str,
) -> None:
    app = create_gateway_app(DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10))

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        host=oversized_host,
        init_data=_sign_init_data(),
    )

    assert status == 403
    _assert_error_envelope(body, headers, expected_code="forbidden")


@pytest.mark.asyncio
async def test_trailing_slash_on_api_routes_returns_404_not_307(tmp_path: Path) -> None:
    fake = _FakeDaemonClient()
    static_dir = _make_static_dir(tmp_path)
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        client=fake,
        static_dir=static_dir,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )
    signed = _sign_init_data()

    for api_path in ("/dashboard/api/jobs/", "/dashboard/api/overview/", "/dashboard/api/targets/"):
        status, body, headers = await _asgi_request(app, api_path, init_data=signed)
        assert status == 404
        assert "location" not in headers
        _assert_error_envelope(body, headers, expected_code="not_found")

    for miniapp_path in ("/miniapp", "/miniapp/", "/miniapp/jobs/abc"):
        status, body, headers = await _asgi_request(app, miniapp_path)
        assert status == 200
        assert b"miniapp-shell" in body
        assert headers.get("cache-control") == "no-cache"


@pytest.mark.asyncio
async def test_default_client_discovers_daemon_without_token_and_never_reads_token(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    quota_payload = json.dumps({"probing": False, "providers": []}).encode("utf-8")

    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(quota_payload)))
            self.end_headers()
            self.wfile.write(quota_payload)

        def log_message(self, format: str, *args: Any) -> None:
            return None

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    (tmp_path / "daemon.json").write_text(
        json.dumps({"host": "127.0.0.1", "port": port}),
        encoding="utf-8",
    )

    def _forbid_read_daemon_file() -> Any:
        raise AssertionError("gateway must not call read_daemon_file")

    monkeypatch.setattr(daemon_control, "read_daemon_file", _forbid_read_daemon_file)

    try:
        app = create_gateway_app(
            DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10)
        )
        status, body, headers = await _asgi_request(
            app,
            "/dashboard/api/quotas",
            init_data=_sign_init_data(),
        )
    finally:
        server.shutdown()
        server.server_close()
        thread.join(5)

    assert status == 200
    _assert_ok_api_headers(headers)
    assert json.loads(body.decode("utf-8")) == {"probing": False, "providers": []}


@pytest.mark.asyncio
async def test_daemon_broken_body_after_headers_returns_503_with_security_headers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    hits = 0

    class _TruncatedHandler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            nonlocal hits
            hits += 1
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", "1000")
            self.end_headers()
            self.wfile.write(b'{"truncated":')

        def log_message(self, format: str, *args: Any) -> None:
            return None

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _TruncatedHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    (tmp_path / "daemon.json").write_text(
        json.dumps({"host": "127.0.0.1", "port": port}),
        encoding="utf-8",
    )

    try:
        app = create_gateway_app(
            DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10)
        )
        status, body, headers = await _asgi_request(
            app,
            "/dashboard/api/quotas",
            init_data=_sign_init_data(),
        )
    finally:
        server.shutdown()
        server.server_close()
        thread.join(5)

    assert hits == 1
    assert status == 503
    _assert_error_envelope(body, headers, expected_code="daemon_unavailable")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "read_error",
    [
        TimeoutError("body read timed out"),
        http.client.IncompleteRead(b"partial"),
        OSError("broken pipe"),
    ],
    ids=["timeout", "incomplete-read", "os-error"],
)
async def test_gateway_maps_client_body_read_failure_to_503(
    monkeypatch: pytest.MonkeyPatch,
    read_error: Exception,
) -> None:
    class _FailingBodyResponse:
        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_: object) -> None:
            return None

        def read(self) -> bytes:
            raise read_error

    monkeypatch.setattr(
        DaemonClient, "_open", lambda *_args, **_kwargs: _FailingBodyResponse()
    )
    app = create_gateway_app(
        DEFAULT_CONFIG, TEST_TOKEN, now=lambda: float(BASE_AUTH_DATE + 10)
    )

    status, body, headers = await _asgi_request(
        app,
        "/dashboard/api/overview",
        init_data=_sign_init_data(),
    )

    assert status == 503
    _assert_error_envelope(body, headers, expected_code="daemon_unavailable")


@pytest.mark.asyncio
async def test_default_static_dir_serves_committed_miniapp_bundle_and_assets() -> None:
    app = create_gateway_app(
        DEFAULT_CONFIG,
        TEST_TOKEN,
        now=lambda: float(BASE_AUTH_DATE + 10),
    )

    status, body, headers = await _asgi_request(app, "/miniapp/", host=DEFAULT_HOST)

    assert status == 200
    assert headers.get("content-type", "").startswith("text/html")
    assert headers.get("cache-control") == "no-cache"
    assert headers.get("x-content-type-options") == "nosniff"
    _assert_no_cors_or_frame_headers(headers)

    html = body.decode("utf-8")
    assert "telegram-web-app.js" in html
    asset_paths = re.findall(r'["\'](/miniapp/assets/[^"\']+)["\']', html)
    assert asset_paths

    for asset_path in asset_paths:
        asset_status, asset_body, asset_headers = await _asgi_request(
            app,
            asset_path,
            host=DEFAULT_HOST,
        )
        assert asset_status == 200
        assert asset_body
        assert asset_headers.get("cache-control") == "no-store"
        assert asset_headers.get("x-content-type-options") == "nosniff"
        _assert_no_cors_or_frame_headers(asset_headers)
