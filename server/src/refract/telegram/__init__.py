"""Telegram Mini App support: initData validation, Bot API client, gateway, and alerts."""

from __future__ import annotations

from refract.telegram.alerts import (
    DEFAULT_STOP_TIMEOUT_S,
    INITIAL_RECONNECT_DELAY_S,
    MAX_RECONNECT_DELAY_S,
    MAX_SEEN_KEYS,
    TERMINAL_RECHECK_DELAY_S,
    AlertBotClient,
    AlertDaemonClient,
    AlertWorker,
)
from refract.telegram.bot import (
    DEFAULT_API_BASE_URL,
    DEFAULT_MAX_ATTEMPTS,
    DEFAULT_TIMEOUT_S,
    TelegramBotClient,
    TelegramBotError,
    TelegramForbiddenError,
)
from refract.telegram.gateway import GatewayDaemonClient, create_gateway_app
from refract.telegram.initdata import DEFAULT_MAX_AGE_S, InitDataError, validate_init_data

__all__ = [
    "DEFAULT_API_BASE_URL",
    "DEFAULT_MAX_AGE_S",
    "DEFAULT_MAX_ATTEMPTS",
    "DEFAULT_STOP_TIMEOUT_S",
    "DEFAULT_TIMEOUT_S",
    "INITIAL_RECONNECT_DELAY_S",
    "MAX_RECONNECT_DELAY_S",
    "MAX_SEEN_KEYS",
    "TERMINAL_RECHECK_DELAY_S",
    "AlertBotClient",
    "AlertDaemonClient",
    "AlertWorker",
    "GatewayDaemonClient",
    "InitDataError",
    "TelegramBotClient",
    "TelegramBotError",
    "TelegramForbiddenError",
    "create_gateway_app",
    "validate_init_data",
]
