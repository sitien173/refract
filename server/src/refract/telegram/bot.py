"""Telegram Bot API client over stdlib urllib."""

from __future__ import annotations

import http.client
import json
import os
import ssl
import threading
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable
from typing import Any

from refract.logging_setup import get_logger

log = get_logger("telegram.bot")

DEFAULT_API_BASE_URL = "https://api.telegram.org"
API_BASE_URL_ENV = "REFRACT_TELEGRAM_API_BASE_URL"
DEFAULT_TIMEOUT_S = 10.0
_CONNECT_TIMEOUT_S = 3.0
MAX_ATTEMPTS = 3
ALLOWED_UPDATES = ["message", "callback_query"]
_DEFAULT_RETRY_AFTER_S = 1.0
_MAX_RESPONSE_BYTES = 64 * 1024


class TelegramBotError(RuntimeError):
    """Raised when a Telegram Bot API request fails."""

    def __init__(self, message: str, *, method: str, status_code: int | None = None, description: str = "") -> None:
        super().__init__(message)
        self.method = method
        self.status_code = status_code
        self.description = description


class TelegramUnauthorizedError(TelegramBotError):
    """Raised on HTTP 401: Telegram rejects the token."""


class TelegramForbiddenError(TelegramBotError):
    """Raised on HTTP 403: Telegram rejects delivery."""


class TelegramConflictError(TelegramBotError):
    """Raised on HTTP 409: another poller uses the same token."""


_FATAL_ERRORS: dict[int, type[TelegramBotError]] = {
    401: TelegramUnauthorizedError,
    403: TelegramForbiddenError,
    409: TelegramConflictError,
}


class _RedirectRefusedError(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__("Redirect refused")
        self.status_code = status_code


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Refuse every redirect so the bot token in the request path is never forwarded."""

    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
        raise _RedirectRefusedError(code)


class _ConnectError(OSError):
    """A connection failed before the Bot API request was sent."""


def _connect(connection: http.client.HTTPConnection, connect: Callable[[], None]) -> None:
    read_timeout = connection.timeout
    connection.timeout = _CONNECT_TIMEOUT_S
    try:
        connect()
    except OSError:
        raise _ConnectError() from None
    finally:
        connection.timeout = read_timeout
    if connection.sock is not None:
        connection.sock.settimeout(read_timeout)


class _HTTPConnection(http.client.HTTPConnection):
    def connect(self) -> None:
        _connect(self, super().connect)


class _HTTPSConnection(http.client.HTTPSConnection):
    def connect(self) -> None:
        _connect(self, super().connect)


class _HTTPHandler(urllib.request.HTTPHandler):
    def http_open(self, req: Any) -> Any:
        return self.do_open(_HTTPConnection, req)


class _HTTPSHandler(urllib.request.HTTPSHandler):
    def __init__(self) -> None:
        super().__init__()
        self._ssl_context = ssl.create_default_context()

    def https_open(self, req: Any) -> Any:
        return self.do_open(_HTTPSConnection, req, context=self._ssl_context)


def _open(request: urllib.request.Request, timeout: float) -> Any:
    return urllib.request.build_opener(_NoRedirect(), _HTTPHandler(), _HTTPSHandler()).open(request, timeout=timeout)


def _decode_json_object(raw: bytes) -> dict[str, Any] | None:
    try:
        parsed = json.loads(raw.decode("utf-8", errors="replace")) if raw else None
    except ValueError:
        return None
    return parsed if isinstance(parsed, dict) else None


def _read_error_payload(error: urllib.error.HTTPError) -> dict[str, Any] | None:
    try:
        raw = error.read(_MAX_RESPONSE_BYTES)
    except (OSError, http.client.HTTPException):
        return None
    finally:
        try:
            error.close()
        except (OSError, http.client.HTTPException):
            pass
    return _decode_json_object(raw)


def _validate_base_url(base_url: str) -> str:
    cleaned = base_url.strip() if isinstance(base_url, str) else ""
    message = "Telegram API base URL must use http or https with a host"
    if not cleaned or any(ch.isspace() for ch in cleaned) or "?" in cleaned or "#" in cleaned:
        raise ValueError(message)
    parsed = urllib.parse.urlsplit(cleaned)
    try:
        _ = parsed.port
    except ValueError:
        raise ValueError(message) from None
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        raise ValueError(message)
    return cleaned.rstrip("/")


def _retry_after(payload: dict[str, Any] | None) -> float:
    parameters = payload.get("parameters") if payload else None
    value = parameters.get("retry_after") if isinstance(parameters, dict) else None
    if isinstance(value, (int, float)) and not isinstance(value, bool) and value >= 0:
        return float(value)
    return _DEFAULT_RETRY_AFTER_S


class TelegramBotClient:
    """Retry HTTP 429 and, except for sendMessage, one connection failure before sending."""

    def __init__(self, token: str, *, base_url: str | None = None) -> None:
        cleaned = token.strip() if isinstance(token, str) else ""
        if not cleaned:
            raise ValueError("Telegram bot token must not be empty")
        self._token = cleaned
        if base_url is None:
            base_url = os.environ.get(API_BASE_URL_ENV, "").strip() or DEFAULT_API_BASE_URL
        self._base_url = _validate_base_url(base_url)
        self._stop: threading.Event | None = None

    def __repr__(self) -> str:
        return "TelegramBotClient(<redacted>)"

    def bind_stop(self, stop: threading.Event) -> None:
        """Wake rate-limit waits when `stop` is set."""
        self._stop = stop

    def send_message(self, chat_id: int, text: str, reply_markup: dict[str, Any] | None = None, parse_mode: str | None = None) -> dict[str, Any]:
        """Send text with optional formatting."""
        payload: dict[str, Any] = {"chat_id": chat_id, "text": text}
        if reply_markup is not None:
            payload["reply_markup"] = reply_markup
        if parse_mode is not None:
            payload["parse_mode"] = parse_mode
        return self._post("sendMessage", payload)

    def edit_message_text(
        self, chat_id: int, message_id: int, text: str, reply_markup: dict[str, Any] | None = None,
        parse_mode: str | None = None,
    ) -> dict[str, Any]:
        """Replace the text. Without `reply_markup`, the inline keyboard is removed."""
        markup = reply_markup if reply_markup is not None else {"inline_keyboard": []}
        payload = {"chat_id": chat_id, "message_id": message_id, "text": text, "reply_markup": markup}
        if parse_mode is not None:
            payload["parse_mode"] = parse_mode
        return self._post("editMessageText", payload)

    def edit_message_reply_markup(
        self, chat_id: int, message_id: int, reply_markup: dict[str, Any] | None = None
    ) -> dict[str, Any]:
        """Replace the inline keyboard. Without `reply_markup`, the keyboard is removed."""
        markup = reply_markup if reply_markup is not None else {"inline_keyboard": []}
        return self._post("editMessageReplyMarkup", {"chat_id": chat_id, "message_id": message_id, "reply_markup": markup})

    def answer_callback_query(self, callback_query_id: str, text: str = "") -> dict[str, Any]:
        payload: dict[str, Any] = {"callback_query_id": callback_query_id}
        if text:
            payload["text"] = text
        return self._post("answerCallbackQuery", payload)

    def get_updates(self, offset: int | None = None, timeout: int = 0) -> list[dict[str, Any]]:
        """Long-poll for updates. The HTTP timeout exceeds the poll `timeout`."""
        payload: dict[str, Any] = {"timeout": timeout, "allowed_updates": ALLOWED_UPDATES}
        if offset is not None:
            payload["offset"] = offset
        result = self._post("getUpdates", payload, timeout_s=DEFAULT_TIMEOUT_S + timeout).get("result")
        return [item for item in result if isinstance(item, dict)] if isinstance(result, list) else []

    def _scrub(self, text: str) -> str:
        return text.replace(self._token, "[REDACTED]").replace(self._base_url, "[REDACTED]")

    def _description(self, payload: dict[str, Any] | None) -> str:
        description = payload.get("description") if payload else None
        return self._scrub(description) if isinstance(description, str) else ""

    def _wait(self, seconds: float) -> bool:
        """Sleep. Return True when a stop request ended the wait early."""
        if self._stop is None:
            threading.Event().wait(seconds)
            return False
        return self._stop.wait(seconds)

    def _error(self, method: str, status: int | None, payload: dict[str, Any] | None) -> TelegramBotError:
        description = self._description(payload)
        error_class = _FATAL_ERRORS.get(status) if status is not None else None
        if error_class is not None:
            return error_class(
                f"Telegram Bot API {method} failed (HTTP {status})",
                method=method,
                status_code=status,
                description=description,
            )
        log.error(
            "Telegram Bot API %s failed (code=%s)",
            method,
            status,
            extra={"event": "telegram.bot.api_error", "method": method, "status_code": status},
        )
        return TelegramBotError(
            f"Telegram Bot API {method} failed (HTTP {status})",
            method=method,
            status_code=status,
            description=description,
        )

    def _post(self, method: str, payload: dict[str, Any], *, timeout_s: float = DEFAULT_TIMEOUT_S) -> dict[str, Any]:
        url = f"{self._base_url}/bot{self._token}/{method}"
        body = json.dumps(payload).encode("utf-8")
        headers = {"Content-Type": "application/json", "Accept": "application/json"}
        connect_retried = False
        rate_limit_attempts = 0
        for _ in range(MAX_ATTEMPTS + 1):
            raw: bytes | None = None
            try:
                request = urllib.request.Request(url, data=body, method="POST", headers=headers)
                with _open(request, timeout_s) as response:
                    raw = response.read(_MAX_RESPONSE_BYTES)
            except ValueError:
                raise TelegramBotError(f"Telegram Bot API {method} failed to build request", method=method) from None
            except _RedirectRefusedError as exc:
                log.error(
                    "Telegram Bot API %s refused redirect (HTTP %d)",
                    method,
                    exc.status_code,
                    extra={"event": "telegram.bot.redirect_refused", "method": method, "status_code": exc.status_code},
                )
                raise TelegramBotError(
                    f"Telegram Bot API {method} refused redirect (HTTP {exc.status_code})",
                    method=method,
                    status_code=exc.status_code,
                ) from None
            except urllib.error.HTTPError as exc:
                error_payload = _read_error_payload(exc)
                if exc.code != 429:
                    raise self._error(method, exc.code, error_payload) from None
                rate_limit_attempts += 1
                if rate_limit_attempts >= MAX_ATTEMPTS:
                    log.error(
                        "Telegram Bot API %s rate limited after %d attempts",
                        method,
                        MAX_ATTEMPTS,
                        extra={"event": "telegram.bot.rate_limit_exhausted", "method": method},
                    )
                    raise self._error(method, 429, error_payload) from None
                wait_s = _retry_after(error_payload)
                log.warning(
                    "Telegram Bot API %s rate limited; waiting %.1fs",
                    method,
                    wait_s,
                    extra={"event": "telegram.bot.rate_limited", "method": method, "retry_after_s": wait_s},
                )
                if self._wait(wait_s):
                    raise self._error(method, 429, error_payload) from None
                continue
            except (urllib.error.URLError, http.client.HTTPException, TimeoutError, OSError) as exc:
                kind = type(exc).__name__
                log.warning(
                    "Telegram Bot API %s network error (%s)",
                    method,
                    kind,
                    extra={"event": "telegram.bot.network_failed", "method": method, "error_kind": kind},
                )
                if (
                    method != "sendMessage"
                    and not connect_retried
                    and isinstance(exc, urllib.error.URLError)
                    and isinstance(exc.reason, _ConnectError)
                ):
                    connect_retried = True
                    continue
                raise TelegramBotError(f"Telegram Bot API {method} network error ({kind})", method=method) from None
            parsed = _decode_json_object(raw or b"")
            if parsed is None:
                raise TelegramBotError(f"Telegram Bot API {method} returned invalid JSON", method=method)
            if parsed.get("ok") is True:
                return parsed
            code = parsed.get("error_code")
            raise self._error(method, code if isinstance(code, int) and not isinstance(code, bool) else None, parsed)
        raise TelegramBotError(f"Telegram Bot API {method} failed", method=method)


__all__ = [
    "ALLOWED_UPDATES",
    "DEFAULT_API_BASE_URL",
    "TelegramBotClient",
    "TelegramBotError",
    "TelegramConflictError",
    "TelegramForbiddenError",
    "TelegramUnauthorizedError",
]
