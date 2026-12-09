"""Tests for the Telegram Bot API client against a local HTTP server."""

from __future__ import annotations

import json
import logging
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

from refract.telegram.bot import (
    DEFAULT_API_BASE_URL,
    TelegramBotClient,
    TelegramBotError,
    TelegramForbiddenError,
)

TEST_TOKEN = "123456:TEST-TOKEN"


@dataclass(slots=True)
class RecordedRequest:
    method: str
    path: str
    content_type: str
    body: dict[str, Any]


@dataclass
class FakeTelegramServer:
    base_url: str
    requests: list[RecordedRequest] = field(default_factory=list)
    attempts: int = 0


ResponseSpec = tuple[int, dict[str, Any] | None, dict[str, str]] | tuple[str, int] | str


@contextmanager
def _fake_telegram_server(
    handler_fn: Callable[[int, RecordedRequest], ResponseSpec],
    monkeypatch: pytest.MonkeyPatch,
) -> Iterator[FakeTelegramServer]:
    for key in ("HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"):
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)

    lock = threading.Lock()
    state = FakeTelegramServer(base_url="")

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b"{}"
            body = json.loads(raw.decode("utf-8"))
            recorded = RecordedRequest(
                method="POST",
                path=self.path,
                content_type=self.headers.get("Content-Type", ""),
                body=body,
            )
            with lock:
                state.attempts += 1
                attempt = state.attempts
                state.requests.append(recorded)
            spec = handler_fn(attempt, recorded)
            if spec == "drop":
                self.close_connection = True
                return
            if isinstance(spec, tuple) and len(spec) == 2 and spec[0] == "incomplete":
                status = spec[1]
                self.protocol_version = "HTTP/1.1"
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                self.wfile.write(b'64\r\n{"ok": fal')
                self.wfile.flush()
                self.close_connection = True
                return
            assert isinstance(spec, tuple) and len(spec) == 3
            status, payload, extra_headers = spec
            encoded = json.dumps(payload).encode("utf-8") if payload is not None else b""
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            for header_name, header_value in extra_headers.items():
                self.send_header(header_name, header_value)
            self.end_headers()
            if encoded:
                self.wfile.write(encoded)

        def log_message(self, format: str, *args: Any) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    state.base_url = f"http://127.0.0.1:{server.server_port}"
    thread = threading.Thread(
        target=server.serve_forever,
        kwargs={"poll_interval": 0.05},
        daemon=True,
    )
    thread.start()
    try:
        yield state
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def _assert_no_secret_in_logs(
    caplog: pytest.LogCaptureFixture,
    token: str,
    base_url: str,
) -> None:
    log_dump = caplog.text + " ".join(
        f"{record.getMessage()} {record.__dict__}" for record in caplog.records
    )
    assert token not in log_dump
    assert base_url not in log_dump
    assert f"/bot{token}" not in log_dump


def _assert_no_secret_in_error(
    exc: BaseException,
    token: str,
    base_url: str,
) -> None:
    assert token not in str(exc)
    assert token not in repr(exc)
    assert base_url not in str(exc)
    assert base_url not in repr(exc)
    assert exc.__cause__ is None
    assert exc.__context__ is None


def test_send_message_posts_web_app_inline_keyboard(monkeypatch: pytest.MonkeyPatch) -> None:
    with _fake_telegram_server(
        lambda _attempt, _req: (200, {"ok": True, "result": {"message_id": 11}}, {}),
        monkeypatch,
    ) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        response = client.send_message(
            chat_id=987654321,
            text="Job abc failed",
            button_text="Open job",
            button_url="https://example.com/miniapp/jobs/abc",
        )

    assert response == {"ok": True, "result": {"message_id": 11}}
    assert len(server.requests) == 1
    req = server.requests[0]
    assert req.path == f"/bot{TEST_TOKEN}/sendMessage"
    assert req.content_type == "application/json"
    assert req.body == {
        "chat_id": 987654321,
        "text": "Job abc failed",
        "reply_markup": {
            "inline_keyboard": [
                [
                    {
                        "text": "Open job",
                        "web_app": {"url": "https://example.com/miniapp/jobs/abc"},
                    }
                ]
            ]
        },
    }


def test_set_chat_menu_button_posts_web_app_menu_button(monkeypatch: pytest.MonkeyPatch) -> None:
    with _fake_telegram_server(
        lambda _attempt, _req: (200, {"ok": True, "result": True}, {}),
        monkeypatch,
    ) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        response = client.set_chat_menu_button(
            chat_id=987654321,
            text="Open Refract",
            url="https://example.com/miniapp/",
        )

    assert response == {"ok": True, "result": True}
    assert len(server.requests) == 1
    req = server.requests[0]
    assert req.path == f"/bot{TEST_TOKEN}/setChatMenuButton"
    assert req.content_type == "application/json"
    assert req.body == {
        "chat_id": 987654321,
        "menu_button": {
            "type": "web_app",
            "text": "Open Refract",
            "web_app": {"url": "https://example.com/miniapp/"},
        },
    }


def test_http_429_sleeps_retry_after_and_retries(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    sleeps: list[float] = []

    def respond(attempt: int, _req: RecordedRequest) -> ResponseSpec:
        if attempt == 1:
            return (
                429,
                {
                    "ok": False,
                    "error_code": 429,
                    "description": f"Too Many Requests for {TEST_TOKEN}",
                    "parameters": {"retry_after": 7},
                },
                {},
            )
        return (200, {"ok": True, "result": {"message_id": 22}}, {})

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, sleep=sleeps.append)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            result = client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert result == {"ok": True, "result": {"message_id": 22}}
    assert server.attempts == 2
    assert sleeps == [7.0]
    assert caplog.records
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_http_429_exhausted_raises_without_leaking_token(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    sleeps: list[float] = []

    def respond(_attempt: int, _req: RecordedRequest) -> ResponseSpec:
        return (
            429,
            {
                "ok": False,
                "error_code": 429,
                "description": f"Too Many Requests ({TEST_TOKEN})",
                "parameters": {"retry_after": 2},
            },
            {},
        )

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, sleep=sleeps.append)
        with (
            caplog.at_level(logging.DEBUG, logger="refract"),
            pytest.raises(TelegramBotError) as caught,
        ):
            client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert not isinstance(caught.value, TelegramForbiddenError)
    assert caught.value.status_code == 429
    assert server.attempts == 3
    assert sleeps == [2.0, 2.0]
    assert caplog.records
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    assert TEST_TOKEN not in caught.value.description
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_http_403_raises_distinct_forbidden_error_without_retrying(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    sleeps: list[float] = []

    def respond(_attempt: int, _req: RecordedRequest) -> ResponseSpec:
        return (
            403,
            {
                "ok": False,
                "error_code": 403,
                "description": f"Forbidden: bot blocked {TEST_TOKEN}",
            },
            {},
        )

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, sleep=sleeps.append)
        with (
            caplog.at_level(logging.DEBUG, logger="refract"),
            pytest.raises(TelegramForbiddenError) as caught,
        ):
            client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert caught.value.status_code == 403
    assert server.attempts == 1
    assert sleeps == []
    assert not any(r.levelno >= logging.WARNING for r in caplog.records)
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    assert TEST_TOKEN not in caught.value.description
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_network_error_retries_three_times_then_fails(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    with _fake_telegram_server(lambda _attempt, _req: "drop", monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with (
            caplog.at_level(logging.DEBUG, logger="refract"),
            pytest.raises(TelegramBotError) as caught,
        ):
            client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert not isinstance(caught.value, TelegramForbiddenError)
    assert caught.value.status_code is None
    assert server.attempts == 3
    assert caplog.records
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_network_error_recovers_on_third_attempt(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    def respond(attempt: int, _req: RecordedRequest) -> ResponseSpec:
        if attempt < 3:
            return "drop"
        return (200, {"ok": True, "result": {"message_id": 33}}, {})

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            result = client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert result == {"ok": True, "result": {"message_id": 33}}
    assert server.attempts == 3
    assert caplog.records
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_timeout_retries_three_times_then_fails(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    release = threading.Event()

    def slow_respond(_attempt: int, _req: RecordedRequest) -> ResponseSpec:
        release.wait(timeout=5)
        return (200, {"ok": True, "result": True}, {})

    with _fake_telegram_server(slow_respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, timeout_s=0.05)
        try:
            with (
                caplog.at_level(logging.DEBUG, logger="refract"),
                pytest.raises(TelegramBotError) as caught,
            ):
                client.set_chat_menu_button(1, "Open", "https://example.com/miniapp/")
        finally:
            release.set()

    assert server.attempts == 3
    assert caplog.records
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_redirect_is_refused_without_leaking_token(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    with _fake_telegram_server(
        lambda _attempt, _req: (302, None, {"Location": "http://127.0.0.1:9/steal"}),
        monkeypatch,
    ) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with (
            caplog.at_level(logging.DEBUG, logger="refract"),
            pytest.raises(TelegramBotError) as caught,
        ):
            client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert server.attempts == 1
    assert caught.value.status_code == 302
    assert caplog.records
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_other_http_and_api_errors_raise_without_retrying(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    responses: list[ResponseSpec] = [
        (400, {"ok": False, "error_code": 400, "description": f"Bad Request {TEST_TOKEN}"}, {}),
        (200, {"ok": False, "error_code": 403, "description": "Forbidden in payload"}, {}),
        (200, {"ok": False, "error_code": 400, "description": "Bad payload"}, {}),
    ]

    with _fake_telegram_server(
        lambda attempt, _req: responses[attempt - 1],
        monkeypatch,
    ) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            with pytest.raises(TelegramBotError) as err_400:
                client.send_message(1, "A", "B", "https://example.com/miniapp/")
            with pytest.raises(TelegramForbiddenError) as err_ok_403:
                client.send_message(1, "A", "B", "https://example.com/miniapp/")
            with pytest.raises(TelegramBotError) as err_ok_400:
                client.send_message(1, "A", "B", "https://example.com/miniapp/")

    assert server.attempts == 3
    assert not isinstance(err_400.value, TelegramForbiddenError)
    assert err_400.value.status_code == 400
    assert err_ok_403.value.status_code == 403
    assert not isinstance(err_ok_400.value, TelegramForbiddenError)
    assert err_ok_400.value.status_code == 400
    _assert_no_secret_in_error(err_400.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_client_repr_hides_token_and_api_url() -> None:
    default_client = TelegramBotClient(TEST_TOKEN)
    custom_url = "http://127.0.0.1:9999"
    custom_client = TelegramBotClient(TEST_TOKEN, base_url=custom_url)

    assert DEFAULT_API_BASE_URL == "https://api.telegram.org"
    assert repr(default_client) == "TelegramBotClient(<redacted>)"
    assert repr(custom_client) == "TelegramBotClient(<redacted>)"
    assert TEST_TOKEN not in repr(default_client)
    assert DEFAULT_API_BASE_URL not in repr(default_client)
    assert "api.telegram.org" not in repr(default_client)
    assert TEST_TOKEN not in repr(custom_client)
    assert custom_url not in repr(custom_client)


@pytest.mark.parametrize(
    "kwargs",
    [
        {"bot_token": ""},
        {"bot_token": "   "},
        {"bot_token": TEST_TOKEN, "max_attempts": 0},
        {"bot_token": TEST_TOKEN, "timeout_s": 0},
        {"bot_token": TEST_TOKEN, "base_url": ""},
    ],
    ids=["empty-token", "blank-token", "zero-attempts", "zero-timeout", "empty-base-url"],
)
def test_invalid_constructor_args_raise_value_error(kwargs: dict[str, Any]) -> None:
    with pytest.raises(ValueError) as caught:
        TelegramBotClient(**kwargs)
    assert TEST_TOKEN not in str(caught.value)
    assert TEST_TOKEN not in repr(caught.value)


@pytest.mark.parametrize(
    "bad_base_url",
    [
        "api.telegram.org",
        "127.0.0.1:8080",
        "ftp://example.com",
        "https://",
        "http://",
        "https://example.com:badport",
        "https://example.com/with space",
        "https://example.com?",
        "https://example.com#",
    ],
    ids=[
        "schemeless-host",
        "schemeless-host-port",
        "ftp-scheme",
        "https-no-host",
        "http-no-host",
        "bad-port",
        "embedded-space",
        "bare-query",
        "bare-fragment",
    ],
)
def test_invalid_base_url_rejected_in_constructor_without_leaking_token(bad_base_url: str) -> None:
    with pytest.raises(ValueError) as caught:
        TelegramBotClient(TEST_TOKEN, base_url=bad_base_url)

    assert TEST_TOKEN not in str(caught.value)
    assert TEST_TOKEN not in repr(caught.value)
    assert bad_base_url not in str(caught.value)
    assert bad_base_url not in repr(caught.value)


def test_request_construction_failure_raises_sanitized_bot_error(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    client = TelegramBotClient(TEST_TOKEN, base_url="http://127.0.0.1:8766")
    bad_base = "api.telegram.org"
    client._base_url = bad_base

    with (
        caplog.at_level(logging.DEBUG, logger="refract"),
        pytest.raises(TelegramBotError) as caught,
    ):
        client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert not isinstance(caught.value, TelegramForbiddenError)
    assert caught.value.status_code is None
    assert caplog.records
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, bad_base)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, bad_base)


def test_http_403_with_interrupted_body_raises_forbidden_error(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    with _fake_telegram_server(lambda _attempt, _req: ("incomplete", 403), monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with (
            caplog.at_level(logging.DEBUG, logger="refract"),
            pytest.raises(TelegramForbiddenError) as caught,
        ):
            client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert caught.value.status_code == 403
    assert caught.value.description == ""
    assert server.attempts == 1
    assert not any(r.levelno >= logging.WARNING for r in caplog.records)
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_http_429_with_interrupted_body_uses_default_delay_and_retries(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    sleeps: list[float] = []

    def respond(attempt: int, _req: RecordedRequest) -> ResponseSpec:
        if attempt == 1:
            return ("incomplete", 429)
        return (200, {"ok": True, "result": {"message_id": 44}}, {})

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, sleep=sleeps.append)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            result = client.send_message(1, "Alert", "View", "https://example.com/miniapp/")

    assert result == {"ok": True, "result": {"message_id": 44}}
    assert server.attempts == 2
    assert sleeps == [1.0]
    assert caplog.records
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)


def test_http_429_stop_aware_sleep_aborts_retry_promptly(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    seen_first = threading.Event()
    stop = threading.Event()

    def respond(_attempt: int, _req: RecordedRequest) -> ResponseSpec:
        seen_first.set()
        return (
            429,
            {
                "ok": False,
                "error_code": 429,
                "description": f"Too Many Requests ({TEST_TOKEN})",
                "parameters": {"retry_after": 30},
            },
            {},
        )

    def trigger_stop() -> None:
        if seen_first.wait(timeout=2.0):
            time.sleep(0.05)
            stop.set()

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url, sleep=stop.wait)
        stopper = threading.Thread(target=trigger_stop, daemon=True)
        stopper.start()
        started = time.monotonic()
        try:
            with (
                caplog.at_level(logging.DEBUG, logger="refract"),
                pytest.raises(TelegramBotError) as caught,
            ):
                client.send_message(1, "Alert", "View", "https://example.com/miniapp/")
        finally:
            stop.set()
            stopper.join(timeout=2.0)

    elapsed = time.monotonic() - started
    assert elapsed < 1.0
    assert caught.value.status_code == 429
    assert server.attempts == 1
    _assert_no_secret_in_error(caught.value, TEST_TOKEN, server.base_url)
    _assert_no_secret_in_logs(caplog, TEST_TOKEN, server.base_url)
