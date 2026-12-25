"""Tests for the Telegram Bot API client against a local fake Bot API."""

from __future__ import annotations

import json
import logging
import socket
import threading
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

from refract.telegram.bot import (
    TelegramBotClient,
    TelegramBotError,
    TelegramConflictError,
    TelegramForbiddenError,
    TelegramUnauthorizedError,
)

TEST_TOKEN = "123456:TEST-TOKEN"


@dataclass(slots=True)
class RecordedRequest:
    path: str
    content_type: str
    body: dict[str, Any]


@dataclass
class FakeTelegramServer:
    base_url: str
    requests: list[RecordedRequest] = field(default_factory=list)
    attempts: int = 0


ResponseSpec = tuple[int, dict[str, Any] | None, dict[str, str]] | str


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
            body = json.loads(self.rfile.read(length).decode("utf-8")) if length else {}
            recorded = RecordedRequest(self.path, self.headers.get("Content-Type", ""), body)
            with lock:
                state.attempts += 1
                attempt = state.attempts
                state.requests.append(recorded)
            spec = handler_fn(attempt, recorded)
            if spec == "drop":
                self.close_connection = True
                return
            assert isinstance(spec, tuple)
            status, payload, extra_headers = spec
            encoded = json.dumps(payload).encode("utf-8") if payload is not None else b""
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            for name, value in extra_headers.items():
                self.send_header(name, value)
            self.end_headers()
            if encoded:
                self.wfile.write(encoded)

        def log_message(self, format: str, *args: Any) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    state.base_url = f"http://127.0.0.1:{server.server_port}"
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()
    try:
        yield state
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def _assert_no_secret(caplog: pytest.LogCaptureFixture, exc: BaseException | None, base_url: str) -> None:
    dump = caplog.text + " ".join(f"{r.getMessage()} {r.__dict__}" for r in caplog.records)
    assert TEST_TOKEN not in dump
    assert base_url not in dump
    assert "api.telegram.org/bot" not in dump
    if exc is not None:
        assert TEST_TOKEN not in str(exc) + repr(exc)
        assert base_url not in str(exc) + repr(exc)
        assert exc.__cause__ is None


_OK = (200, {"ok": True, "result": {"message_id": 11}}, {})


def test_send_message_posts_json_with_inline_keyboard(monkeypatch: pytest.MonkeyPatch) -> None:
    markup = {"inline_keyboard": [[{"text": "A", "callback_data": "s:abcd1234:0:0"}]]}
    with _fake_telegram_server(lambda _a, _r: _OK, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        result = client.send_message(987, "Pick one", markup)

    assert result["result"]["message_id"] == 11
    request = server.requests[0]
    assert request.path == f"/bot{TEST_TOKEN}/sendMessage"
    assert request.content_type == "application/json"
    assert request.body == {"chat_id": 987, "text": "Pick one", "reply_markup": markup}


def test_send_message_without_markup_and_no_parse_mode(monkeypatch: pytest.MonkeyPatch) -> None:
    with _fake_telegram_server(lambda _a, _r: _OK, monkeypatch) as server:
        TelegramBotClient(TEST_TOKEN, base_url=server.base_url).send_message(1, "<b>x</b>")

    assert server.requests[0].body == {"chat_id": 1, "text": "<b>x</b>"}


def test_edit_and_answer_methods_post_expected_bodies(monkeypatch: pytest.MonkeyPatch) -> None:
    with _fake_telegram_server(lambda _a, _r: (200, {"ok": True, "result": True}, {}), monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        client.edit_message_text(5, 6, "Closed")
        client.edit_message_reply_markup(5, 6)
        client.answer_callback_query("cb1", "Closed")

    paths = [request.path.rsplit("/", 1)[1] for request in server.requests]
    assert paths == ["editMessageText", "editMessageReplyMarkup", "answerCallbackQuery"]
    assert server.requests[0].body == {
        "chat_id": 5,
        "message_id": 6,
        "text": "Closed",
        "reply_markup": {"inline_keyboard": []},
    }
    assert server.requests[1].body == {
        "chat_id": 5,
        "message_id": 6,
        "reply_markup": {"inline_keyboard": []},
    }
    assert server.requests[2].body == {"callback_query_id": "cb1", "text": "Closed"}


def test_get_updates_sends_offset_timeout_and_allowed_updates(monkeypatch: pytest.MonkeyPatch) -> None:
    updates = [{"update_id": 4, "message": {"text": "hi"}}]
    with _fake_telegram_server(lambda _a, _r: (200, {"ok": True, "result": updates}, {}), monkeypatch) as server:
        result = TelegramBotClient(TEST_TOKEN, base_url=server.base_url).get_updates(offset=4, timeout=3)

    assert result == updates
    assert server.requests[0].body == {
        "offset": 4,
        "timeout": 3,
        "allowed_updates": ["message", "callback_query"],
    }


def test_http_429_waits_retry_after_and_retries(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    waits: list[float] = []

    def respond(attempt: int, _req: RecordedRequest) -> ResponseSpec:
        if attempt == 1:
            body = {"ok": False, "error_code": 429, "description": f"slow {TEST_TOKEN}", "parameters": {"retry_after": 7}}
            return 429, body, {}
        return _OK

    with _fake_telegram_server(respond, monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        monkeypatch.setattr(client, "_wait", lambda seconds: waits.append(seconds) or False)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            result = client.send_message(1, "x")

    assert result["ok"] is True
    assert server.attempts == 2
    assert waits == [7.0]
    assert caplog.records
    _assert_no_secret(caplog, None, server.base_url)


def test_http_429_exhausted_raises_without_leaking(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    body = {"ok": False, "error_code": 429, "description": f"slow {TEST_TOKEN}", "parameters": {"retry_after": 2}}
    with _fake_telegram_server(lambda _a, _r: (429, body, {}), monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        monkeypatch.setattr(client, "_wait", lambda _seconds: False)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(TelegramBotError) as caught:
            client.send_message(1, "x")

    assert caught.value.status_code == 429
    assert server.attempts == 3
    assert TEST_TOKEN not in caught.value.description
    _assert_no_secret(caplog, caught.value, server.base_url)


@pytest.mark.parametrize(
    ("status", "error_class"),
    [(401, TelegramUnauthorizedError), (403, TelegramForbiddenError), (409, TelegramConflictError)],
)
def test_fatal_statuses_raise_distinct_errors_without_retry(
    status: int, error_class: type[TelegramBotError], monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    body = {"ok": False, "error_code": status, "description": f"nope {TEST_TOKEN}"}
    with _fake_telegram_server(lambda _a, _r: (status, body, {}), monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(error_class) as caught:
            client.get_updates(timeout=0)

    assert caught.value.status_code == status
    assert server.attempts == 1
    assert TEST_TOKEN not in caught.value.description
    _assert_no_secret(caplog, caught.value, server.base_url)


def test_ok_false_in_a_200_body_maps_to_the_same_errors(monkeypatch: pytest.MonkeyPatch) -> None:
    body = {"ok": False, "error_code": 409, "description": "Conflict"}
    with _fake_telegram_server(lambda _a, _r: (200, body, {}), monkeypatch) as server, pytest.raises(TelegramConflictError):
        TelegramBotClient(TEST_TOKEN, base_url=server.base_url).get_updates()


def test_network_error_is_not_retried(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    with _fake_telegram_server(lambda _a, _r: "drop", monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(TelegramBotError) as caught:
            client.send_message(1, "x")

    assert caught.value.status_code is None
    assert server.attempts == 1
    _assert_no_secret(caplog, caught.value, server.base_url)


@pytest.mark.parametrize("method", ["edit", "answer"])
@pytest.mark.parametrize("failure", [TimeoutError, ConnectionRefusedError, socket.gaierror])
def test_connect_failure_retries_once(
    method: str, failure: type[OSError], monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    connect = socket.create_connection
    timeouts: list[float] = []

    def flaky_connect(address: Any, timeout: float = socket._GLOBAL_DEFAULT_TIMEOUT, *args: Any, **kwargs: Any) -> socket.socket:
        timeouts.append(timeout)
        if len(timeouts) == 1:
            raise failure(f"{TEST_TOKEN} api.telegram.org/bot")
        return connect(address, timeout, *args, **kwargs)

    with _fake_telegram_server(lambda _a, _r: _OK, monkeypatch) as server:
        monkeypatch.setattr(socket, "create_connection", flaky_connect)
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"):
            result = client.edit_message_text(1, 2, "x") if method == "edit" else client.answer_callback_query("cb")

    assert result["ok"] is True
    assert timeouts == [3.0, 3.0]
    assert server.attempts == 1
    assert len(caplog.records) == 1
    _assert_no_secret(caplog, None, server.base_url)


@pytest.mark.parametrize("method, expected_attempts", [("edit", 2), ("send", 1)])
def test_connect_failure_exhaustion(
    method: str, expected_attempts: int, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    attempts = 0

    def fail_connect(*args: Any, **kwargs: Any) -> socket.socket:
        nonlocal attempts
        attempts += 1
        raise OSError(f"{TEST_TOKEN} api.telegram.org/bot")

    with _fake_telegram_server(lambda _a, _r: _OK, monkeypatch) as server:
        monkeypatch.setattr(socket, "create_connection", fail_connect)
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(TelegramBotError) as caught:
            if method == "edit":
                client.edit_message_text(1, 2, "x")
            else:
                client.send_message(1, "x")

    assert attempts == expected_attempts
    assert server.attempts == 0
    assert len(caplog.records) == expected_attempts
    _assert_no_secret(caplog, caught.value, server.base_url)


def test_broken_response_is_not_retried(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    with _fake_telegram_server(lambda _a, _r: "drop", monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(TelegramBotError) as caught:
            client.edit_message_text(1, 2, "x")

    assert server.attempts == 1
    _assert_no_secret(caplog, caught.value, server.base_url)


def test_redirect_is_refused_without_following_or_leaking(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    target = {"Location": "http://127.0.0.1:9/steal"}
    with _fake_telegram_server(lambda _a, _r: (302, None, target), monkeypatch) as server:
        client = TelegramBotClient(TEST_TOKEN, base_url=server.base_url)
        with caplog.at_level(logging.DEBUG, logger="refract"), pytest.raises(TelegramBotError) as caught:
            client.send_message(1, "x")

    assert caught.value.status_code == 302
    assert server.attempts == 1
    _assert_no_secret(caplog, caught.value, server.base_url)


def test_response_is_capped_at_64_kib(monkeypatch: pytest.MonkeyPatch) -> None:
    big = {"ok": True, "result": {"message_id": 1, "pad": "x" * (70 * 1024)}}
    with _fake_telegram_server(lambda _a, _r: (200, big, {}), monkeypatch) as server, pytest.raises(TelegramBotError, match="invalid JSON"):
        TelegramBotClient(TEST_TOKEN, base_url=server.base_url).send_message(1, "x")


def test_repr_hides_the_token() -> None:
    client = TelegramBotClient(TEST_TOKEN)
    assert TEST_TOKEN not in repr(client)
    assert TEST_TOKEN not in str(client)


@pytest.mark.parametrize("base_url", ["", "ftp://example.com", "http://", "http://h/?q=1", "http://h #x"])
def test_invalid_base_url_is_rejected(base_url: str) -> None:
    with pytest.raises(ValueError, match="base URL"):
        TelegramBotClient(TEST_TOKEN, base_url=base_url)


def test_empty_token_is_rejected() -> None:
    with pytest.raises(ValueError, match="token"):
        TelegramBotClient("  ")


def test_the_environment_selects_the_bot_api_server(monkeypatch: pytest.MonkeyPatch) -> None:
    def handler(_attempt: int, _request: RecordedRequest) -> ResponseSpec:
        return 200, {"ok": True, "result": []}, {}

    with _fake_telegram_server(handler, monkeypatch) as server:
        monkeypatch.setenv("REFRACT_TELEGRAM_API_BASE_URL", server.base_url)
        assert TelegramBotClient(TEST_TOKEN).get_updates(None, 0) == []
    assert [request.path for request in server.requests] == [f"/bot{TEST_TOKEN}/getUpdates"]
