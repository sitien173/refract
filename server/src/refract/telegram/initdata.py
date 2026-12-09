"""Telegram Mini App initData signature and freshness validation."""

from __future__ import annotations

import hashlib
import hmac
import json
import time
import urllib.parse

DEFAULT_MAX_AGE_S = 3600
MAX_CLOCK_SKEW_S = 60
_WEBAPP_DATA_KEY = b"WebAppData"


class InitDataError(ValueError):
    """Raised when Telegram Mini App initData is missing, invalid, or expired."""


def _parse_fields(init_data: str) -> dict[str, str]:
    if not init_data or not init_data.strip():
        raise InitDataError("Missing initData")
    try:
        pairs = urllib.parse.parse_qsl(init_data, keep_blank_values=True, strict_parsing=True)
    except ValueError as exc:
        raise InitDataError("Malformed initData query string") from exc
    fields: dict[str, str] = {}
    for key, value in pairs:
        if key in fields:
            raise InitDataError("Duplicate initData field")
        fields[key] = value
    return fields


def _verify_signature(fields: dict[str, str], received_hash: str, bot_token: str) -> None:
    data_check_string = "\n".join(f"{key}={value}" for key, value in sorted(fields.items()))
    secret_key = hmac.new(_WEBAPP_DATA_KEY, bot_token.encode("utf-8"), hashlib.sha256).digest()
    expected_hash = hmac.new(
        secret_key,
        data_check_string.encode("utf-8"),
        hashlib.sha256,
    ).hexdigest()
    if not hmac.compare_digest(expected_hash.encode("ascii"), received_hash.encode("utf-8")):
        raise InitDataError("Invalid initData signature")


def _check_auth_date(fields: dict[str, str], *, max_age_s: int, now: float) -> None:
    raw_auth_date = fields.get("auth_date")
    if raw_auth_date is None or not (raw_auth_date.isascii() and raw_auth_date.isdigit()):
        raise InitDataError("Invalid initData auth_date")
    auth_date = int(raw_auth_date)
    if now - auth_date > max_age_s:
        raise InitDataError("initData has expired")
    if auth_date - now > MAX_CLOCK_SKEW_S:
        raise InitDataError("initData auth_date is in the future")


def _extract_user_id(fields: dict[str, str]) -> int:
    raw_user = fields.get("user")
    if not raw_user:
        raise InitDataError("Missing initData user")
    try:
        user = json.loads(raw_user)
    except ValueError as exc:
        raise InitDataError("Malformed initData user") from exc
    if not isinstance(user, dict):
        raise InitDataError("Malformed initData user")
    user_id = user.get("id")
    if isinstance(user_id, bool) or not isinstance(user_id, int) or user_id <= 0:
        raise InitDataError("Invalid initData user id")
    return user_id


def validate_init_data(
    init_data: str,
    bot_token: str,
    *,
    max_age_s: int = DEFAULT_MAX_AGE_S,
    now: float | None = None,
) -> int:
    """Validate Telegram Mini App initData and return the authenticated user ID."""
    if not bot_token:
        raise InitDataError("Bot token is required")
    if isinstance(max_age_s, bool) or max_age_s < 0:
        raise InitDataError("Invalid max_age_s")
    fields = _parse_fields(init_data)
    received_hash = fields.pop("hash", None)
    if not received_hash:
        raise InitDataError("Missing initData hash")
    _verify_signature(fields, received_hash, bot_token)
    current_time = time.time() if now is None else now
    _check_auth_date(fields, max_age_s=max_age_s, now=current_time)
    return _extract_user_id(fields)


__all__ = [
    "DEFAULT_MAX_AGE_S",
    "MAX_CLOCK_SKEW_S",
    "InitDataError",
    "validate_init_data",
]
