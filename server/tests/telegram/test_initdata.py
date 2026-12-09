"""Tests for Telegram Mini App initData verification."""

from __future__ import annotations

import hashlib
import hmac
import json
from urllib.parse import urlencode

import pytest

from refract.telegram.initdata import InitDataError, validate_init_data

TEST_TOKEN = "123456:TEST-TOKEN"
BASE_AUTH_DATE = 1_700_000_000


def _sign_fields(fields: dict[str, str], bot_token: str = TEST_TOKEN) -> str:
    data_check_string = "\n".join(f"{key}={value}" for key, value in sorted(fields.items()))
    secret_key = hmac.new(b"WebAppData", bot_token.encode("utf-8"), hashlib.sha256).digest()
    signature = hmac.new(
        secret_key,
        data_check_string.encode("utf-8"),
        hashlib.sha256,
    ).hexdigest()
    return urlencode({**fields, "hash": signature})


def _valid_fields(
    *,
    user_id: int = 123456789,
    auth_date: int = BASE_AUTH_DATE,
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    fields: dict[str, str] = {
        "query_id": "AAHdF6IQAAAAAN0XohDhrOrc",
        "user": json.dumps(
            {
                "id": user_id,
                "first_name": "Ngô Sĩ",
                "username": "operator",
                "language_code": "en",
            },
            separators=(",", ":"),
        ),
        "auth_date": str(auth_date),
    }
    if extra:
        fields.update(extra)
    return fields


def test_valid_init_data_returns_user_id() -> None:
    signed = _sign_fields(_valid_fields(user_id=987654321))
    assert validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 10) == 987654321


def test_valid_init_data_with_blank_value_passes() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, extra={"start_param": ""}))
    assert validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 1) == 42


def test_valid_init_data_at_exact_max_age_passes() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, auth_date=BASE_AUTH_DATE))
    assert validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 3600) == 42


def test_changed_field_fails_validation() -> None:
    fields = _valid_fields(user_id=42)
    signed = _sign_fields(fields)
    tampered = signed.replace("AAHdF6IQAAAAAN0XohDhrOrc", "AAHdF6IQAAAAAN0XohDhrOrd")

    with pytest.raises(InitDataError) as caught:
        validate_init_data(tampered, TEST_TOKEN, now=BASE_AUTH_DATE + 10)

    assert TEST_TOKEN not in str(caught.value)


@pytest.mark.parametrize(
    "bad_hash",
    [
        "0" * 64,
        "not-hex",
        "",
        "é" * 64,
    ],
    ids=["wrong-hex", "non-hex", "empty-hash", "non-ascii-hash"],
)
def test_wrong_hash_fails_validation(bad_hash: str) -> None:
    payload = urlencode({**_valid_fields(user_id=42), "hash": bad_hash})

    with pytest.raises(InitDataError) as caught:
        validate_init_data(payload, TEST_TOKEN, now=BASE_AUTH_DATE + 10)

    assert TEST_TOKEN not in str(caught.value)


def test_missing_hash_fails_validation() -> None:
    payload = urlencode(_valid_fields(user_id=42))

    with pytest.raises(InitDataError):
        validate_init_data(payload, TEST_TOKEN, now=BASE_AUTH_DATE + 10)


def test_wrong_bot_token_fails_without_leaking_token() -> None:
    other_token = "999999:OTHER-TOKEN"
    signed = _sign_fields(_valid_fields(user_id=42), bot_token=TEST_TOKEN)

    with pytest.raises(InitDataError) as caught:
        validate_init_data(signed, other_token, now=BASE_AUTH_DATE + 10)

    assert TEST_TOKEN not in str(caught.value)
    assert other_token not in str(caught.value)


def test_auth_date_older_than_3600s_fails() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, auth_date=BASE_AUTH_DATE))

    with pytest.raises(InitDataError):
        validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 3601)


def test_auth_date_respects_custom_max_age() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, auth_date=BASE_AUTH_DATE))

    with pytest.raises(InitDataError):
        validate_init_data(signed, TEST_TOKEN, max_age_s=60, now=BASE_AUTH_DATE + 61)


def test_auth_date_within_clock_skew_passes() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, auth_date=BASE_AUTH_DATE + 60))
    assert validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE) == 42


def test_auth_date_beyond_clock_skew_fails() -> None:
    signed = _sign_fields(_valid_fields(user_id=42, auth_date=BASE_AUTH_DATE + 61))

    with pytest.raises(InitDataError):
        validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE)


@pytest.mark.parametrize(
    "auth_date_value",
    [None, "", "not-a-number", "12.5", "1_700_000_000"],
    ids=["missing", "empty", "text", "float", "underscore"],
)
def test_missing_or_invalid_auth_date_fails(auth_date_value: str | None) -> None:
    fields = _valid_fields(user_id=42)
    if auth_date_value is None:
        del fields["auth_date"]
    else:
        fields["auth_date"] = auth_date_value
    signed = _sign_fields(fields)

    with pytest.raises(InitDataError):
        validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 10)


@pytest.mark.parametrize(
    "user_value",
    [
        None,
        "",
        "{not-json",
        "[]",
        "{}",
        '{"id": "123"}',
        '{"id": true}',
        '{"id": 0}',
        '{"id": -5}',
    ],
    ids=[
        "missing",
        "empty",
        "bad-json",
        "non-object",
        "missing-id",
        "string-id",
        "bool-id",
        "zero-id",
        "negative-id",
    ],
)
def test_missing_or_malformed_user_fails(user_value: str | None) -> None:
    fields = _valid_fields(user_id=42)
    if user_value is None:
        del fields["user"]
    else:
        fields["user"] = user_value
    signed = _sign_fields(fields)

    with pytest.raises(InitDataError):
        validate_init_data(signed, TEST_TOKEN, now=BASE_AUTH_DATE + 10)


@pytest.mark.parametrize(
    "raw_query",
    [
        "",
        "   ",
        "no_equals_sign",
        "a=1&&b=2",
    ],
    ids=["empty", "whitespace", "no-equals", "empty-segment"],
)
def test_malformed_query_string_fails(raw_query: str) -> None:
    with pytest.raises(InitDataError):
        validate_init_data(raw_query, TEST_TOKEN, now=BASE_AUTH_DATE + 10)


def test_duplicate_keys_fail_validation() -> None:
    signed = _sign_fields(_valid_fields(user_id=42))
    duplicate = f"{signed}&auth_date={BASE_AUTH_DATE}"

    with pytest.raises(InitDataError):
        validate_init_data(duplicate, TEST_TOKEN, now=BASE_AUTH_DATE + 10)


def test_empty_bot_token_fails_validation() -> None:
    signed = _sign_fields(_valid_fields(user_id=42))

    with pytest.raises(InitDataError):
        validate_init_data(signed, "", now=BASE_AUTH_DATE + 10)
