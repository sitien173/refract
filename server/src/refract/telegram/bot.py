"""Send-only Telegram Bot API client."""

from __future__ import annotations

import http.client
import json
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable
from typing import Any

from refract.logging_setup import get_logger

log = get_logger("telegram.bot")

DEFAULT_API_BASE_URL = "https://api.telegram.org"
DEFAULT_TIMEOUT_S = 10.0
DEFAULT_MAX_ATTEMPTS = 3
_DEFAULT_RETRY_AFTER_S = 1.0
_MAX_RESPONSE_BYTES = 64 * 1024


class TelegramBotError(RuntimeError):
    """Raised when a Telegram Bot API request fails."""

    def __init__(
        self,
        message: str,
        *,
        method: str,
        status_code: int | None = None,
        description: str = "",
    ) -> None:
        super().__init__(message)
        self.method = method
        self.status_code = status_code
        self.description = description


class TelegramForbiddenError(TelegramBotError):
    """Raised when Telegram rejects delivery with HTTP 403 Forbidden."""


class _RedirectRefusedError(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__("Redirect refused")
        self.status_code = status_code


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Refuse every redirect so the bot token in the request path is never forwarded."""

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Any,
        newurl: str,
    ) -> urllib.request.Request | None:
        raise _RedirectRefusedError(code)


def _open(request: urllib.request.Request, timeout: float) -> Any:
    """Open a Telegram Bot API request with default proxy handling and redirects refused."""
    return urllib.request.build_opener(_NoRedirect()).open(request, timeout=timeout)


def _decode_json_object(raw: bytes) -> dict[str, Any] | None:
    if not raw:
        return None
    try:
        parsed = json.loads(raw.decode("utf-8", errors="replace"))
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
    if not cleaned or any(ch.isspace() for ch in cleaned) or "?" in cleaned or "#" in cleaned:
        raise ValueError("Telegram API base URL must use http or https with a host")
    parsed = urllib.parse.urlsplit(cleaned)
    invalid_port = False
    try:
        _ = parsed.port
    except ValueError:
        invalid_port = True
    if invalid_port or parsed.scheme not in {"http", "https"} or not parsed.hostname:
        raise ValueError("Telegram API base URL must use http or https with a host")
    return cleaned.rstrip("/")


def _extract_retry_after(payload: dict[str, Any] | None) -> float:
    if payload is None:
        return _DEFAULT_RETRY_AFTER_S
    parameters = payload.get("parameters")
    if not isinstance(parameters, dict):
        return _DEFAULT_RETRY_AFTER_S
    value = parameters.get("retry_after")
    if isinstance(value, (int, float)) and not isinstance(value, bool) and value >= 0:
        return float(value)
    return _DEFAULT_RETRY_AFTER_S


class TelegramBotClient:
    """Send-only Telegram Bot API client over stdlib urllib.request."""

    def __init__(
        self,
        bot_token: str,
        *,
        base_url: str = DEFAULT_API_BASE_URL,
        timeout_s: float = DEFAULT_TIMEOUT_S,
        sleep: Callable[[float], Any] | None = None,
        stop: threading.Event | None = None,
        max_attempts: int = DEFAULT_MAX_ATTEMPTS,
    ) -> None:
        token = bot_token.strip() if isinstance(bot_token, str) else ""
        if not token:
            raise ValueError("Telegram bot token must not be empty")
        cleaned_base = _validate_base_url(base_url)
        if isinstance(timeout_s, bool) or timeout_s <= 0:
            raise ValueError("timeout_s must be positive")
        if isinstance(max_attempts, bool) or max_attempts < 1:
            raise ValueError("max_attempts must be at least 1")
        self._token = token
        self._base_url = cleaned_base
        self._timeout_s = float(timeout_s)
        self._has_custom_sleep = sleep is not None
        self._stop = stop
        if sleep is not None:
            self._sleep: Callable[[float], Any] = sleep
        elif stop is not None:
            self._sleep = stop.wait
        else:
            self._sleep = time.sleep
        self._max_attempts = max_attempts

    @property
    def has_custom_sleep(self) -> bool:
        return self._has_custom_sleep

    def with_stop(self, stop: threading.Event) -> TelegramBotClient:
        """Return a client bound to `stop` so rate-limit waits wake on shutdown."""
        return TelegramBotClient(
            self._token,
            base_url=self._base_url,
            timeout_s=self._timeout_s,
            sleep=self._sleep if self._has_custom_sleep else None,
            stop=stop,
            max_attempts=self._max_attempts,
        )

    def __repr__(self) -> str:
        return "TelegramBotClient(<redacted>)"

    def send_message(
        self,
        chat_id: int,
        text: str,
        button_text: str,
        button_url: str,
    ) -> dict[str, Any]:
        """Send a text message with a Web App inline keyboard button."""
        payload: dict[str, Any] = {
            "chat_id": chat_id,
            "text": text,
            "reply_markup": {
                "inline_keyboard": [
                    [
                        {
                            "text": button_text,
                            "web_app": {"url": button_url},
                        }
                    ]
                ]
            },
        }
        return self._post("sendMessage", payload)

    def set_chat_menu_button(
        self,
        chat_id: int,
        text: str,
        url: str,
    ) -> dict[str, Any]:
        """Configure the chat menu button to launch a Web App."""
        payload: dict[str, Any] = {
            "chat_id": chat_id,
            "menu_button": {
                "type": "web_app",
                "text": text,
                "web_app": {"url": url},
            },
        }
        return self._post("setChatMenuButton", payload)

    def _scrub(self, text: str) -> str:
        return text.replace(self._token, "[REDACTED]").replace(self._base_url, "[REDACTED]")

    def _extract_description(self, payload: dict[str, Any] | None) -> str:
        if payload is None:
            return ""
        description = payload.get("description")
        if not isinstance(description, str):
            return ""
        return self._scrub(description)

    def _handle_ok_false(self, method: str, payload: dict[str, Any]) -> TelegramBotError:
        raw_code = payload.get("error_code")
        status_code = (
            raw_code if isinstance(raw_code, int) and not isinstance(raw_code, bool) else None
        )
        description = self._extract_description(payload)
        if status_code == 403:
            return TelegramForbiddenError(
                f"Telegram Bot API {method} forbidden (HTTP 403)",
                method=method,
                status_code=403,
                description=description,
            )
        log.error(
            "Telegram Bot API %s returned ok=false (code=%s)",
            method,
            status_code,
            extra={
                "event": "telegram.bot.api_error",
                "method": method,
                "status_code": status_code,
            },
        )
        return TelegramBotError(
            f"Telegram Bot API {method} failed",
            method=method,
            status_code=status_code,
            description=description,
        )

    def _handle_http_error(
        self,
        method: str,
        attempt: int,
        exc: urllib.error.HTTPError,
    ) -> TelegramBotError | None:
        """Handle an HTTPError. Returns None when the caller should retry."""
        status = exc.code
        payload = _read_error_payload(exc)
        description = self._extract_description(payload)
        if status == 429:
            if attempt < self._max_attempts:
                retry_after = _extract_retry_after(payload)
                log.warning(
                    "Telegram Bot API %s rate limited (HTTP 429); retrying after %.1fs (%d/%d)",
                    method,
                    retry_after,
                    attempt + 1,
                    self._max_attempts,
                    extra={
                        "event": "telegram.bot.rate_limited",
                        "method": method,
                        "status_code": 429,
                        "retry_after_s": retry_after,
                        "attempt": attempt,
                    },
                )
                interrupted = bool(self._sleep(retry_after)) or (
                    self._stop is not None and self._stop.is_set()
                )
                if interrupted:
                    return TelegramBotError(
                        f"Telegram Bot API {method} cancelled during rate-limit wait",
                        method=method,
                        status_code=429,
                        description=description,
                    )
                return None
            log.error(
                "Telegram Bot API %s rate limited after %d attempts",
                method,
                self._max_attempts,
                extra={
                    "event": "telegram.bot.rate_limit_exhausted",
                    "method": method,
                    "status_code": 429,
                    "attempts": self._max_attempts,
                },
            )
            return TelegramBotError(
                f"Telegram Bot API {method} rate limited (HTTP 429)",
                method=method,
                status_code=429,
                description=description,
            )
        if status == 403:
            return TelegramForbiddenError(
                f"Telegram Bot API {method} forbidden (HTTP 403)",
                method=method,
                status_code=403,
                description=description,
            )
        log.error(
            "Telegram Bot API %s failed with HTTP %d",
            method,
            status,
            extra={"event": "telegram.bot.http_error", "method": method, "status_code": status},
        )
        return TelegramBotError(
            f"Telegram Bot API {method} failed (HTTP {status})",
            method=method,
            status_code=status,
            description=description,
        )

    def _post(self, method: str, payload: dict[str, Any]) -> dict[str, Any]:
        url = f"{self._base_url}/bot{self._token}/{method}"
        body = json.dumps(payload).encode("utf-8")
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json",
        }
        for attempt in range(1, self._max_attempts + 1):
            raw: bytes | None = None
            error: TelegramBotError | None = None
            try:
                request = urllib.request.Request(url, data=body, method="POST", headers=headers)
                with _open(request, self._timeout_s) as response:
                    raw = response.read(_MAX_RESPONSE_BYTES)
            except ValueError:
                log.error(
                    "Telegram Bot API %s failed to build request",
                    method,
                    extra={"event": "telegram.bot.invalid_request", "method": method},
                )
                error = TelegramBotError(
                    f"Telegram Bot API {method} failed to build request",
                    method=method,
                )
            except _RedirectRefusedError as exc:
                log.error(
                    "Telegram Bot API %s refused redirect (HTTP %d)",
                    method,
                    exc.status_code,
                    extra={
                        "event": "telegram.bot.redirect_refused",
                        "method": method,
                        "status_code": exc.status_code,
                    },
                )
                error = TelegramBotError(
                    f"Telegram Bot API {method} refused redirect (HTTP {exc.status_code})",
                    method=method,
                    status_code=exc.status_code,
                )
            except urllib.error.HTTPError as exc:
                error = self._handle_http_error(method, attempt, exc)
                if error is None:
                    continue
            except (urllib.error.URLError, http.client.HTTPException, TimeoutError, OSError) as exc:
                error_kind = type(exc).__name__
                if attempt < self._max_attempts and not (
                    self._stop is not None and self._stop.is_set()
                ):
                    log.warning(
                        "Telegram Bot API %s network error (%s) on attempt %d/%d; retrying",
                        method,
                        error_kind,
                        attempt,
                        self._max_attempts,
                        extra={
                            "event": "telegram.bot.network_retry",
                            "method": method,
                            "error_kind": error_kind,
                            "attempt": attempt,
                        },
                    )
                    continue
                log.error(
                    "Telegram Bot API %s network error (%s) after %d attempts",
                    method,
                    error_kind,
                    self._max_attempts,
                    extra={
                        "event": "telegram.bot.network_failed",
                        "method": method,
                        "error_kind": error_kind,
                        "attempts": self._max_attempts,
                    },
                )
                error = TelegramBotError(
                    f"Telegram Bot API {method} network error after {self._max_attempts} attempts"
                    f" ({error_kind})",
                    method=method,
                )
            if error is not None:
                raise error
            parsed = _decode_json_object(raw or b"")
            if parsed is None:
                log.error(
                    "Telegram Bot API %s returned invalid JSON",
                    method,
                    extra={"event": "telegram.bot.invalid_json", "method": method},
                )
                raise TelegramBotError(
                    f"Telegram Bot API {method} returned invalid JSON",
                    method=method,
                )
            if parsed.get("ok") is True:
                return parsed
            raise self._handle_ok_false(method, parsed)
        raise TelegramBotError(f"Telegram Bot API {method} failed", method=method)


__all__ = [
    "DEFAULT_API_BASE_URL",
    "DEFAULT_MAX_ATTEMPTS",
    "DEFAULT_TIMEOUT_S",
    "TelegramBotClient",
    "TelegramBotError",
    "TelegramForbiddenError",
]
